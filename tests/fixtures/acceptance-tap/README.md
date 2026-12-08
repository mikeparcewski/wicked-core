# node TAP shapes for the acceptance negative control (core#2143)

Each file is the stdout of `node --disable-sigusr1 --test --test-reporter=tap <case>.mjs` (node v26.11.1,
on a developer host; the `-served` runs of weak, suite, toplevel and hook without `--disable-sigusr1`) with
`ACCEPT_URL` set to:

- `node26-<case>-served.tap`: a server answering every request `200` with the JSON `{}`;
- `node26-<case>-standin.tap`: a server answering every request as the engine's negative-control stand-in
  does: `200`, `text/plain`, a fixed marker line;
- `node26-<case>-crash.tap`: a loopback port where nothing listens (the case's module or `describe`
  fails before its tests register).

The case file's directory in each `location` and file-point line is rewritten to `/wicked-accept/`, where
the engine mounts cases. The strong case is the garden template
`skills/qe-acceptance-test-writer/assets/rest-case.test.mjs` (garden 27a17a1c) filled with `TOOL = "echo"`,
path `/echo` and body `{ ok: true }`.

## weak.mjs

```js
import { test } from "node:test";
import assert from "node:assert/strict";
const BASE = process.env.ACCEPT_URL;
test("the server answers", async () => {
  try { await fetch(`${BASE}/mcp`); } catch {}
  assert.ok(true);
});
test("the openapi document is served", async () => {
  const res = await fetch(`${BASE}/api/openapi.json`);
  assert.equal(res.status, 200);
});
```

## suite.mjs

```js
import { describe, it } from "node:test";
import assert from "node:assert/strict";
describe("s", () => {
  it("strong", async () => { assert.equal((await fetch(`${process.env.ACCEPT_URL}/x`)).status, 200); });
  it("weak", () => assert.ok(true));
});
```

## toplevel.mjs

```js
import { test } from "node:test";
import assert from "node:assert/strict";
const r = await fetch(`${process.env.ACCEPT_URL}/mcp`);
test("weak after a module-level request", () => assert.ok(r));
```

## hook.mjs

```js
import { before, test } from "node:test";
import assert from "node:assert/strict";
let init;
before(async () => { init = await fetch(`${process.env.ACCEPT_URL}/mcp`); });
test("init answered", () => assert.equal(init.status, 200));
test("weak", () => assert.ok(true));
```

## asyncdesc.mjs

```js
import { describe, it } from "node:test";
import assert from "node:assert/strict";
describe("s", async () => {
  const r = await fetch(`${process.env.ACCEPT_URL}/x`);
  it("weak", () => assert.ok(r));
});
```

## unchecked.mjs

```js
import { test } from "node:test";
import assert from "node:assert/strict";
test("the MCP endpoint answers", async () => {
  const res = await fetch(`${process.env.ACCEPT_URL}/mcp`, { method: "POST", body: "{}" });
  assert.ok(res);
});
```

## status.mjs

```js
import { test } from "node:test";
import assert from "node:assert/strict";
test("the OpenAPI document is served", async () => {
  const res = await fetch(`${process.env.ACCEPT_URL}/api/openapi.json`);
  assert.equal(res.status, 200);
});
test("a missing bearer is refused", async () => {
  const res = await fetch(`${process.env.ACCEPT_URL}/api/openapi.json`);
  assert.equal(res.status, 401);
});
```
