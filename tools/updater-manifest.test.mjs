import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

import { downloadUrl, filesToSign, updaterManifest, versionOf } from './updater-manifest.mjs'

const REPO = 'buun-group/buun-mail'
const names = (version) => [`Buun.Mail_${version}_amd64.AppImage`, `Buun.Mail_${version}_aarch64.app.tar.gz`, `Buun.Mail_${version}_x64.app.tar.gz`, `Buun.Mail_${version}_x64-setup.exe`]
const assets = (...list) => list.map((name) => ({ name }))

test('a tag gives its version, and anything else is refused', () => {
  assert.equal(versionOf('v0.6.0'), '0.6.0')
  assert.equal(versionOf('v0.6.0-beta.13'), '0.6.0-beta.13')
  for (const wrong of ['0.6.0', 'v0.6', 'v0.6.0 --help', '', undefined]) assert.throws(() => versionOf(wrong), /not a release tag/)
})

test('a beta signs four files, a stable release its .msi too, and nothing else on the release', () => {
  const beta = filesToSign('v0.6.0-beta.2', assets(...names('0.6.0-beta.2'), 'Buun.Mail_0.6.0-beta.2_amd64.deb', 'latest.json'))
  assert.deepEqual(
    beta.map((file) => file.name),
    names('0.6.0-beta.2'),
  )
  const stable = filesToSign('v0.6.0', assets(...names('0.6.0'), 'Buun.Mail_0.6.0_x64_en-US.msi'))
  assert.equal(stable.at(-1).name, 'Buun.Mail_0.6.0_x64_en-US.msi')
})

test('a missing file is refused, so no platform is quietly left without updates', () => {
  assert.throws(() => filesToSign('v0.6.0', assets(...names('0.6.0').slice(1))), /no Buun\.Mail_0\.6\.0_amd64\.AppImage/)
  assert.throws(() => filesToSign('v0.6.0', { message: 'Not Found' }), /asset list/)
})

test('the manifest names every platform with its signature and public link', () => {
  const now = new Date('2026-12-01T00:00:00Z')
  const manifest = updaterManifest('v0.6.0', assets(...names('0.6.0'), 'Buun.Mail_0.6.0_x64_en-US.msi'), REPO, (name) => `sig of ${name}\n`, now)
  assert.equal(manifest.version, '0.6.0')
  assert.equal(manifest.pub_date, '2026-12-01T00:00:00.000Z')
  assert.deepEqual(Object.keys(manifest.platforms).sort(), [
    'darwin-aarch64',
    'darwin-aarch64-app',
    'darwin-x86_64',
    'darwin-x86_64-app',
    'linux-x86_64',
    'linux-x86_64-appimage',
    'windows-x86_64',
    'windows-x86_64-msi',
    'windows-x86_64-nsis',
  ])
  assert.deepEqual(manifest.platforms['windows-x86_64'], { signature: 'sig of Buun.Mail_0.6.0_x64-setup.exe', url: downloadUrl(REPO, 'v0.6.0', 'Buun.Mail_0.6.0_x64-setup.exe') })
  assert.throws(() => updaterManifest('v0.6.0', assets(...names('0.6.0')), REPO, () => ' '), /has no signature/)
})

test('a download link is the public release URL, escaped', () => {
  assert.equal(downloadUrl(REPO, 'v0.6.0', 'a b.exe'), `https://github.com/${REPO}/releases/download/v0.6.0/a%20b.exe`)
})

// The key that signs updates can replace every installed copy, so no job that builds the app may hold it: a build runs
// code from every dependency.
test('only the signing job, which builds nothing, is given the updater key', () => {
  const jobs = readFileSync(new URL('../.github/workflows/build.yml', import.meta.url), 'utf8').split(/^ {2}(?=[a-z-]+:$)/mu)
  const holding = jobs.filter((job) => job.includes('secrets.TAURI_SIGNING_PRIVATE_KEY'))
  assert.deepEqual(
    holding.map((job) => job.split(':')[0]),
    ['sign'],
  )
  assert.ok(!/tauri-action|tauri build|cargo/u.test(holding[0]), 'the signing job builds nothing')
})
