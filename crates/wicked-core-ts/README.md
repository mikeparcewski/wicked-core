# wicked-core-ts

Use Core’s workflow engine in a Node process. You can check your native
installation by listing a built-in workflow without starting a coding agent.

## Read a preset

Use Node 20 or newer. The package at this revision is `0.21.0`. It declares
native packages for macOS and GNU/Linux on x64 and arm64, and Windows x64
with MSVC. Check availability for your platform. Keep optional dependencies
enabled and the native package at the same version as the loader.

**Check the service host before starting governed work.** Native Windows
does not support container workers or governed runs that require repository
checks. The default Linux host checks require `bwrap` from the `bubblewrap`
package. Without that boundary the check is denied. Read the
[platform requirements and isolation warning](https://github.com/mikeparcewski/wicked-core/blob/main/README.md#platform-support)
before scheduling work.

## Decisions that need a person

Use `core.capabilities()` to check the loaded engine. With `operator_pick`, a decision job waits for an offered choice on its current decision step. With `human_only_delivery`, a delivery that requires a person stays paused until the host confirms a human approved it. Your host authenticates the user and passes the final `answeredByHuman` argument to `resolveElicitation` or `confirmGate` as appropriate. Never take that flag from the request body. See the [embedding guide](https://github.com/mikeparcewski/wicked-core/blob/main/docs/embedding-core.md).

## Try a preset

In a project that can resolve that version, run
`npm install wicked-core-ts@0.21.0`. Save this as `presets.cjs`.

```js
process.env.WICKED_MEMORY_EMBEDDER = "hash"
const { Core } = require("wicked-core-ts")

async function main() {
  const core = Core.spawnStub(":memory:")
  try {
    const presets = JSON.parse(await core.listPresets())
    const bug = presets.find(p => p.name === "bug")
    if (!bug) throw new Error("Missing bug preset")
    console.log(bug.title)
  } finally {
    if (!(await core.shutdown())) throw new Error("Core shutdown incomplete")
  }
}

main().catch(error => {
  console.error(error.message)
  process.exitCode = 1
})
```

Run `node presets.cjs`. Expect `Fix a bug` with the default presets. The
stub uses temporary storage. This checks the binding and the catalog.
It does not exercise worker sign-in, repository checks or deployment.

## Run work in your application

For a source build, follow [the local smoke example](https://github.com/mikeparcewski/wicked-core/blob/main/docs/embedding-core.md#try-a-run-with-a-stub-worker).
It launches a stub unit, observes a decision and answers it.

For real jobs, use `Core.spawn(path)`, provide eligible workers and
subscribe before launching. Read the TypeScript declarations for each
return type. Several methods return JSON text. Keep the run ID for
reconnection, close subscriptions and await `shutdown()` before reopening
the store. Choose a persistent path to recover jobs after a restart.

[Integration examples](https://github.com/mikeparcewski/wicked-core/blob/main/docs/embedding-core.md) · [Storage and recovery](https://github.com/mikeparcewski/wicked-core/blob/main/docs/architecture.md#store-and-recover-work) · [Test scope](https://github.com/mikeparcewski/wicked-core/blob/main/docs/whats-tested.md)
