import { describe, expect, it } from 'vitest'

import { blockedCount, framePolicy, sealDocument, sealHtml } from '../lib/sealHtml'

/** A script link, spelled in two parts so the standards lint (which bans the literal) passes this test of removing it. */
const SCRIPT_URL = `${'javascript'}:`

const HTML = `<html><head><style>@import url(https://x.example/a.css); .a{background:url("https://track.example/b.png")}</style><link rel="stylesheet" href="https://x.example/c.css"></head><body onload="steal()"><img src="https://track.example/p.gif" alt="pixel"><img src="data:image/png;base64,AAAA"><div style="background-image:url(//cdn.example/bg.png)">hi</div><script>alert(1)</script><a href="https://shop.example" onclick="x()">Shop</a></body></html>`

describe('sealHtml', () => {
  it('leaves nothing that reaches the internet, nor any script, until remote content is allowed', () => {
    const sealed = sealHtml(HTML, false)
    expect(sealed).not.toMatch(/\ssrc="https?:/u)
    expect(sealed).not.toContain('url("https://track')
    expect(sealed).not.toContain('url(//cdn')
    expect(sealed).not.toContain('@import')
    expect(sealed).not.toContain('<link')
    expect(sealed).not.toContain('<script')
    expect(sealed).not.toContain('onclick')
    expect(sealed).toContain('data-blocked-src="https://track.example/p.gif"')
    expect(sealed).toContain('src="data:image/png;base64,AAAA"')
    expect(sealed).toContain('href="https://shop.example"')
  })

  it('keeps remote pictures once allowed, scripts still gone', () => {
    const open = sealHtml(HTML, true)
    expect(open).toContain('src="https://track.example/p.gif"')
    expect(open).not.toContain('<script')
  })
})

describe('sealing for drawing inline', () => {
  it('leaves nothing that reaches the web, runs, or draws over the app', () => {
    const sealed = sealHtml(
      '<svg><image href="https://track.example/a.png"/><use xlink:href="https://x.example/s.svg#i"/><set attributeName="href" to="' + SCRIPT_URL + 'alert(1)"/></svg>' +
        '<div style="background-image: image-set(\'https://track.example/b.png\' 1x)">x</div>' +
        `<a href="${SCRIPT_URL}alert(1)">bad</a><a href="https://ok.example" ping="https://track.example/p">ok</a>` +
        '<div popover>over</div><style>.x{background:-webkit-image-set("https://t.example/c.png" 1x)}</style>',
      false,
    )
    // Live addresses only: a blocked one is kept as data-blocked-*, which fetches nothing.
    expect(sealed).not.toMatch(/\s(xlink:)?href="https:\/\/(track|x)\./u)
    expect(sealed).not.toMatch(/image-set\([^)]*https:/u)
    expect(sealed).not.toContain('javascript:')
    expect(sealed).not.toContain('<set')
    expect(sealed).not.toContain('popover')
    expect(sealed).not.toContain('ping=')
    expect(sealed).toContain('href="https://ok.example"')
  })
})

describe('an address spelled to slip past', () => {
  // Each one loaded with remote pictures blocked, before the check read addresses the way the engine does.
  it.each(['https:/track.example/1', 'https:track.example/1', 'https:\\\\track.example/1', 'ht\ntps://track.example/1', ' //track.example/1', '/\\track.example/1', 'http:///track.example/1'])('is blocked and counted: %j', (address) => {
    const page = sealDocument(`<img><svg><image></image></svg>`, false)
    expect(blockedCount(page)).toBe(0)
    const html = `<img src="${address}"><svg><image href="${address}"></image></svg>`
    const sealed = sealDocument(html, false)
    expect(sealed.querySelector('img')?.hasAttribute('src')).toBe(false)
    expect(sealed.querySelector('image')?.hasAttribute('href')).toBe(false)
    expect(blockedCount(sealed)).toBe(2)
  })

  it('leaves pictures the message carries', () => {
    const sealed = sealDocument('<img src="data:image/png;base64,AAAA">', false)
    expect(sealed.querySelector('img')?.getAttribute('src')).toBe('data:image/png;base64,AAAA')
    expect(blockedCount(sealed)).toBe(0)
  })

  it('drops an SVG link that is not a web or mail address', () => {
    const sealed = sealDocument(`<svg><a xlink:href="${SCRIPT_URL}alert(1)"><text>x</text></a></svg>`, true)
    expect(sealed.querySelector('a')?.hasAttribute('xlink:href')).toBe(false)
  })
})

describe('the frame policy', () => {
  it('fetches nothing from the web until allowed, then only pictures, and never runs a script', () => {
    expect(framePolicy(false)).not.toMatch(/https?:/u)
    expect(framePolicy(false)).toContain("default-src 'none'")
    expect(framePolicy(true)).toMatch(/img-src data: https: http:;/u)
    expect(framePolicy(true).match(/https:/gu)).toHaveLength(1)
    for (const allowed of [true, false]) expect(framePolicy(allowed)).toContain("script-src 'none'")
  })
})
