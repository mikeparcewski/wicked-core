// Compile-time assertions over `Core.registerRepo`'s remote (core#2173): crew registers a repo
// with its remote and that remote's canonical key, together or not at all. Nothing here runs;
// `npm run typecheck` compiles it or fails.
import type { Core, RepoRemote } from '../index'

type Equal<A, B> = (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2
  ? true
  : false

const remoteShape: Equal<RepoRemote, { gitUrl: string; repoKey: string }> = true
const registerArgs: Equal<
  Parameters<Core['registerRepo']>,
  [name: string, rootPath: string, remote?: RepoRemote | undefined | null]
> = true
// @ts-expect-error a remote without its key is not a RepoRemote
const half: RepoRemote = { gitUrl: 'https://github.com/o/r.git' }

export { remoteShape, registerArgs, half }
