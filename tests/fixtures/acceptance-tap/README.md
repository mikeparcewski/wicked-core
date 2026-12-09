# node TAP shapes for the acceptance negative control (core#2143)

Each file is the stdout of `node --disable-sigusr1 --test --test-reporter=tap <case>.mjs` (node v26.11.1,
on a developer host; the `-served` runs of weak, suite, toplevel and hook without `--disable-sigusr1`) with
`ACCEPT_URL` set to:

- `node26-<case>-served.tap`: a server answering every request `200` with the JSON `{}` (health, jsontop
  and jsondesc: `{"status":"ok"}`; twostatus, dupname, dupweak and mkdirweak: `200` with `{"status":"ok"}`, except
  `/upstream-error`, `500` with `{"error":"upstream"}`);
- `node26-<case>-standin.tap`: a server answering every request as the engine's first negative-control
  stand-in does: `200`, `text/plain`, a fixed marker line (the engine's `STAND_IN` with status `200`);
- `node26-<case>-standin500.tap`: the engine's second stand-in: the same, with status `500`.
- `node26-mkdirweak-standin-eexist.tap`: the first stand-in, run in the working directory its served run
  left behind (its module-level `mkdirSync` then throws `EEXIST`): a control without a fresh HOME and tmp;
- `node26-nested-served.tap`: `nested.mjs` with no server (it sends no request): nested tests and suites.

Each served and stand-in run starts in a fresh, empty working directory (as the engine's controls do).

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

## health.mjs

```js
import { test } from "node:test";
import assert from "node:assert/strict";
test("GET /health returns 200", async () => {
  const res = await fetch(`${process.env.ACCEPT_URL}/health`);
  assert.equal(res.status, 200);
});
```

## jsontop.mjs

```js
import { test } from "node:test";
import assert from "node:assert/strict";
const body = await (await fetch(`${process.env.ACCEPT_URL}/health`)).json();
test("the health document reports ok", () => assert.equal(body.status, "ok"));
```

## jsondesc.mjs

```js
import { describe, it } from "node:test";
import assert from "node:assert/strict";
describe("health", async () => {
  const body = await (await fetch(`${process.env.ACCEPT_URL}/health`)).json();
  it("reports ok", () => assert.equal(body.status, "ok"));
});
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

## twostatus.mjs

```js
import { test } from "node:test";
import assert from "node:assert/strict";
const BASE = process.env.ACCEPT_URL;
test("GET /health returns 200", async () => {
  const res = await fetch(`${BASE}/health`);
  assert.equal(res.status, 200);
});
test("an upstream error answers 500", async () => {
  const res = await fetch(`${BASE}/upstream-error`);
  assert.equal(res.status, 500);
});
```

## dupname.mjs

```js
import { test } from "node:test";
import assert from "node:assert/strict";
const BASE = process.env.ACCEPT_URL;
test("the endpoint answers", async () => {
  const res = await fetch(`${BASE}/health`);
  assert.equal(res.status, 200);
});
test("the endpoint answers", async () => {
  const res = await fetch(`${BASE}/upstream-error`);
  assert.equal(res.status, 500);
});
```

## mkdirweak.mjs

```js
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
mkdirSync("case-fixture");
const BASE = process.env.ACCEPT_URL;
test("the server answers", async () => {
  try { await fetch(`${BASE}/health`); } catch {}
  assert.ok(true);
});
```

## nested.mjs

```js
import { test, describe, it } from "node:test";
test("parent", async (t) => { await t.test("child a", () => {}); await t.test("child b", () => {}); });
describe("d", () => { it("x", () => {}); describe("e", () => { it("y", () => {}); }); });
test("a # hash and \\ slash", () => {});
```

## dupweak.mjs

```js
import { test } from "node:test";
import assert from "node:assert/strict";
const BASE = process.env.ACCEPT_URL;
test("the endpoint answers", async () => {
  const res = await fetch(`${BASE}/health`);
  assert.equal(res.status, 200);
});
test("the endpoint answers", async () => {
  try { await fetch(`${BASE}/health`); } catch {}
  assert.ok(true);
});
```
