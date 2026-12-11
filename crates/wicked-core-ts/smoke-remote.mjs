// Node smoke for `registerRepo`'s remote (core#2173): the stored remote is credential-free, and a
// remote of the wrong shape is refused without quoting the value (napi's own conversion error
// quoted it). Offline; a scratch repo and store under the OS temp dir.
//
// usage: npm run build:debug && npm run smoke:remote

import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'
import { dirname, join } from 'node:path'
import { tmpdir } from 'node:os'
import { execFileSync } from 'node:child_process'
import fs from 'node:fs'

process.env.WICKED_MEMORY_EMBEDDER = 'hash'
const __dirname = dirname(fileURLToPath(import.meta.url))
const { Core } = createRequire(import.meta.url)(join(__dirname, 'index.js'))

const scratch = fs.mkdtempSync(join(tmpdir(), 'wicked-core-ts-remote-'))
const repo = join(scratch, 'repo')
fs.mkdirSync(repo)
const git = (...a) => execFileSync('git', ['-C', repo, ...a], { stdio: 'pipe' })
git('init', '-q', '-b', 'main')
fs.writeFileSync(join(repo, 'a.txt'), 'a\n')
git('add', '.')
git('-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-q', '-m', 'init')

const core = Core.spawn(join(scratch, 'core.db'))
const tok = 'tok3n' // made-up value
const withToken = `https://u:${tok}@github.com/o/r.git`
const failures = []

const stored = JSON.parse(await core.registerRepo('r', repo, { gitUrl: withToken, repoKey: 'github.com/o/r' }))
if (stored.git_url !== 'https://github.com/o/r.git') failures.push(`stored git_url is ${JSON.stringify(stored.git_url).split(tok).join('<T>')}`)
if (stored.repo_key !== 'github.com/o/r') failures.push(`stored repo_key is ${JSON.stringify(stored.repo_key)}`)
// No remote (`null`, `undefined` or left out) keeps the stored pair.
for (const none of [null, undefined]) {
  const kept = JSON.parse(await core.registerRepo('r', repo, none))
  if (kept.git_url !== 'https://github.com/o/r.git' || kept.repo_key !== 'github.com/o/r') failures.push(`a ${none} remote dropped the pair`)
}

for (const [label, remote] of [
  ['a URL object', { gitUrl: new URL(withToken), repoKey: 'k' }],
  ['a boxed string', { gitUrl: new String(withToken), repoKey: 'k' }],
  ['a plain object', { gitUrl: { href: withToken }, repoKey: 'k' }],
  ['an array', { gitUrl: [withToken], repoKey: 'k' }],
  ['a string remote', withToken],
  ['a missing key', { gitUrl: withToken }],
  ['a missing gitUrl', { repoKey: tok }],
  ['a boxed repoKey', { gitUrl: 'https://github.com/o/r.git', repoKey: new String(tok) }],
]) {
  let message = null
  try {
    await core.registerRepo('r', repo, remote)
  } catch (e) {
    message = String(e && e.message)
  }
  if (message === null) failures.push(`${label}: accepted`)
  else if (message.includes(tok)) failures.push(`${label}: the error quoted the token`)
}

fs.rmSync(scratch, { recursive: true, force: true })
if (failures.length > 0) {
  console.error(`smoke:remote FAILED\n  ${failures.join('\n  ')}`)
  process.exit(1)
}
console.log('smoke:remote ok')
process.exit(0)
