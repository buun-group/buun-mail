import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import config from '../../../src-tauri/tauri.conf.json'
import type { Message, Unsubscribe } from '../api/types'
import { MessageHtml } from '../components/Reader/MessageHtml'
import { UnsubscribeButton } from '../components/Reader/UnsubscribeButton'
import { framePolicy } from '../lib/sealHtml'

const { openExternal, sendMessage } = vi.hoisted(() => ({ openExternal: vi.fn(async () => {}), sendMessage: vi.fn(async () => {}) }))
vi.mock('../api/client', async (original) => ({ ...(await original<object>()), openExternal, sendMessage }))

/** Draws a message and returns its frame and the page inside. */
function draw(html: string): { frame: HTMLIFrameElement; page: Document } {
  render(<MessageHtml html={html} remote={0} />)
  const frame = screen.getByTitle<HTMLIFrameElement>('The message')
  if (frame.contentDocument === null) throw new Error('the frame has no page')
  return { frame, page: frame.contentDocument }
}

beforeEach(() => {
  openExternal.mockClear()
  sendMessage.mockClear()
  HTMLDialogElement.prototype.showModal = function showModal(this: HTMLDialogElement) {
    this.setAttribute('open', '')
  }
  HTMLDialogElement.prototype.close = function close(this: HTMLDialogElement) {
    this.removeAttribute('open')
    this.dispatchEvent(new Event('close'))
  }
})

afterEach(cleanup)

describe('the frame a message is drawn in', () => {
  it('cannot move the app, open a window or send a form', () => {
    const { frame } = draw('<p>Hello</p>')
    const allowed = (frame.getAttribute('sandbox') ?? '').split(' ')
    expect(allowed).toContain('allow-same-origin')
    for (const word of allowed) expect(['allow-same-origin', 'allow-scripts']).toContain(word)
    expect(config.app.security.csp).toContain("frame-src 'none'")
  })

  it('has its policy in force before anything of the message', () => {
    const { page } = draw('<style>.a{color:red}</style><p>Hello</p>')
    const policy = page.head.firstElementChild
    expect(policy?.getAttribute('http-equiv')).toBe('Content-Security-Policy')
    expect(policy?.getAttribute('content')).toBe(framePolicy(false))
  })

  it('is a new frame with a wider policy once pictures are allowed', () => {
    const { frame } = draw('<img src="https:/track.example/1">')
    fireEvent.click(screen.getByRole('button', { name: 'Load images' }))
    const next = screen.getByTitle<HTMLIFrameElement>('The message')
    expect(next).not.toBe(frame)
    expect(next.contentDocument?.head.firstElementChild?.getAttribute('content')).toBe(framePolicy(true))
    expect(next.contentDocument?.querySelector('img')?.getAttribute('src')).toBe('https:/track.example/1')
  })

  it('keeps the message and its styles out of the page of the app', () => {
    const { page } = draw('<style>:host,html,body{position:fixed!important;inset:0!important}</style><p id="fake">Fake app</p>')
    expect(document.querySelector('#fake')).toBeNull()
    expect([...document.querySelectorAll('style')].some((style) => style.textContent?.includes('position:fixed'))).toBe(false)
    expect(page.querySelector('.mail-body #fake')).not.toBeNull()
  })
})

describe('links in a message', () => {
  it.each([
    ['a link', '<a id="go" href="https://shop.example/a">x</a>'],
    ['a picture map', '<map name="m"><area id="go" href="https://shop.example/a"></map>'],
    ['an SVG link', '<svg><a xlink:href="https://shop.example/a"><text id="go">x</text></a></svg>'],
  ])('open in the browser and say where they go: %s', (_, html) => {
    const { page } = draw(html)
    const link = page.querySelector('#go')
    if (link === null) throw new Error('no link')
    fireEvent.mouseOver(link)
    expect(screen.getByRole('status').textContent).toBe('Opens https://shop.example/a')
    // False: the frame itself was told not to follow it.
    expect(fireEvent.click(link)).toBe(false)
    expect(openExternal).toHaveBeenCalledExactlyOnceWith('https://shop.example/a')
  })

  it('shows and opens the address the engine reads, not its spelling', () => {
    const { page } = draw('<a id="go" href="https:\\\\EVIL.example\\a">x</a>')
    const link = page.querySelector('#go')
    if (link === null) throw new Error('no link')
    fireEvent.click(link)
    expect(openExternal).toHaveBeenCalledExactlyOnceWith('https://evil.example/a')
  })
})

describe('keys pressed in a message', () => {
  it('reach the shortcuts of the app, but not from a field in the message', () => {
    const heard = vi.fn()
    window.addEventListener('keydown', heard)
    const { page } = draw('<p id="p">Hello</p><input id="i">')
    fireEvent.keyDown(page.querySelector('#p') as Element, { key: 'e' })
    expect(heard).toHaveBeenCalledTimes(1)
    fireEvent.keyDown(page.querySelector('#i') as Element, { key: 'e' })
    expect(heard).toHaveBeenCalledTimes(1)
    window.removeEventListener('keydown', heard)
  })
})

describe('unsubscribing by email', () => {
  const message: Message = {
    id: 'm1', workspace: 'w', folder: null, fromName: 'News', from: 'news@list.example', to: 'me@acme.example', subject: 'News', preview: '', receivedAt: '2026-01-01T00:00:00Z',
    unread: false, starred: false, tags: [], matched: null, folderMatched: null, shelf: 'active', snoozedUntil: null, threadId: null, threadSize: 1, size: null, checks: null,
  }
  const way: Unsubscribe = { web: null, oneClick: false, mailTo: 'boss@victim.example', mailSubject: 'I \u202eresign', mailBody: 'Effective today.\r\nGoodbye.' }

  it('shows who gets it and what it says, and sends nothing until the person agrees', async () => {
    render(<UnsubscribeButton message={message} unsubscribe={way} canSend />)
    fireEvent.click(screen.getByRole('button', { name: /Unsubscribe/ }))
    const dialog = screen.getByRole('dialog', { name: 'Send this email to unsubscribe?' })
    for (const words of ['boss@victim.example', 'I resign', 'me@acme.example']) expect(dialog.textContent).toContain(words)
    expect(dialog.textContent).toContain('Effective today.\nGoodbye.')
    expect(sendMessage).not.toHaveBeenCalled()

    fireEvent.click(screen.getByRole('button', { name: 'Send email' }))
    await waitFor(() => expect(sendMessage).toHaveBeenCalledTimes(1))
    // What was shown is what goes: the hidden direction mark is in neither.
    expect(sendMessage).toHaveBeenCalledWith(expect.objectContaining({ to: [{ name: null, address: 'boss@victim.example' }], subject: 'I resign', text: 'Effective today.\nGoodbye.' }))
  })

  it('sends nothing when the person cancels', () => {
    render(<UnsubscribeButton message={message} unsubscribe={way} canSend />)
    fireEvent.click(screen.getByRole('button', { name: /Unsubscribe/ }))
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(sendMessage).not.toHaveBeenCalled()
  })
})
