/**
 * The manifest the app updates itself from (`latest.json`), made from a release's own files once every build is done.
 *
 * `node tools/updater-manifest.mjs files <tag> <assets.json>` prints the names to sign, one a line.
 * `node tools/updater-manifest.mjs manifest <tag> <assets.json> <folder> <owner/repo>` prints the manifest, reading each
 * file's signature from `<folder>/<name>.sig`.
 *
 * `assets.json` is the release's asset list, as `gh release view <tag> --json assets --jq .assets` prints it. Every URL
 * is the public download link: a GitHub API URL allows 60 calls an hour per address, and past that the app cannot
 * update.
 */
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'

/** The version a tag names: `v0.6.0-beta.2` is `0.6.0-beta.2`. */
export function versionOf(tag) {
  const match = /^v(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)$/.exec(tag)
  if (match === null) throw new Error(`"${tag}" is not a release tag such as v0.6.0.`)
  return match[1]
}

/**
 * Each file the app can update itself from, with the platforms that take it: a copy asks for its own kind (`-nsis`,
 * `-msi`) first, then for the plain name. An `.msi` is there for a stable release only: the format takes no beta version.
 */
function updaterFiles(version) {
  return [
    { name: `Buun.Mail_${version}_amd64.AppImage`, platforms: ['linux-x86_64', 'linux-x86_64-appimage'], needed: true },
    { name: `Buun.Mail_${version}_aarch64.app.tar.gz`, platforms: ['darwin-aarch64', 'darwin-aarch64-app'], needed: true },
    { name: `Buun.Mail_${version}_x64.app.tar.gz`, platforms: ['darwin-x86_64', 'darwin-x86_64-app'], needed: true },
    { name: `Buun.Mail_${version}_x64-setup.exe`, platforms: ['windows-x86_64', 'windows-x86_64-nsis'], needed: true },
    { name: `Buun.Mail_${version}_x64_en-US.msi`, platforms: ['windows-x86_64-msi'], needed: false },
  ]
}

/** The files to sign among a release's assets. A missing one throws: those copies would never hear of an update again. */
export function filesToSign(tag, assets) {
  if (!Array.isArray(assets) || !assets.every((asset) => typeof asset?.name === 'string')) throw new Error('The asset list is not an array of { name }.')
  const names = new Set(assets.map((asset) => asset.name))
  return updaterFiles(versionOf(tag)).filter((file) => {
    if (file.needed && !names.has(file.name)) throw new Error(`The release for ${tag} has no ${file.name}.`)
    return names.has(file.name)
  })
}

/** The public download link of one asset of a release. */
export function downloadUrl(repo, tag, name) {
  return `https://github.com/${repo}/releases/download/${encodeURIComponent(tag)}/${encodeURIComponent(name)}`
}

/** The manifest, with `signatureOf` giving each file's signature. An empty signature throws. */
export function updaterManifest(tag, assets, repo, signatureOf, now = new Date()) {
  const platforms = Object.fromEntries(
    filesToSign(tag, assets).flatMap((file) => {
      const signature = signatureOf(file.name).trim()
      if (signature === '') throw new Error(`${file.name} has no signature.`)
      return file.platforms.map((platform) => [platform, { signature, url: downloadUrl(repo, tag, file.name) }])
    }),
  )
  return { version: versionOf(tag), notes: '', pub_date: now.toISOString(), platforms }
}

const USAGE = 'usage: node tools/updater-manifest.mjs files <tag> <assets.json>\n       node tools/updater-manifest.mjs manifest <tag> <assets.json> <folder> <owner/repo>'

if (process.argv[1] !== undefined && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [command, tag, assetsPath, folder, repo] = process.argv.slice(2)
  if (!tag || !assetsPath || !(command === 'files' || (command === 'manifest' && folder && repo))) {
    console.error(USAGE)
    process.exit(2)
  }
  try {
    const assets = JSON.parse(readFileSync(assetsPath, 'utf8'))
    const out =
      command === 'files'
        ? filesToSign(tag, assets)
            .map((file) => file.name)
            .join('\n')
        : JSON.stringify(updaterManifest(tag, assets, repo, (name) => readFileSync(join(folder, `${name}.sig`), 'utf8')), null, 2)
    process.stdout.write(`${out}\n`)
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error))
    process.exit(1)
  }
}
