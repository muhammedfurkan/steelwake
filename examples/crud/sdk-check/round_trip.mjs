// Hand-written check: drives the generated SDK against a live example-crud server.
// Usage: node round_trip.mjs <compiled client.js> <baseUrl>
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";

const [, , clientPath, baseUrl] = process.argv;
const { Client, ApiError } = await import(pathToFileURL(clientPath).href);
const client = new Client({ baseUrl });

const ada = await client.createUser({ body: { name: "Ada", email: "ada@example.com" } });
assert.equal(ada.name, "Ada");
assert.equal(typeof ada.id, "number");

const again = await client.getUser({ path: { id: ada.id } });
assert.deepEqual(again, ada);

await client.createUser({ body: { name: "Grace", email: "grace@example.com" } });
const page = await client.listUsers({ query: { limit: 1, offset: 1 } });
assert.equal(page.length, 1);
assert.equal(page[0].name, "Grace");
assert.ok((await client.listUsers()).length >= 2, "listUsers() works with no arguments");

// Typed errors: conflict and validation carry the problem document.
await assert.rejects(client.createUser({ body: { name: "Eve", email: "ada@example.com" } }), (e) => {
  assert.ok(e instanceof ApiError);
  assert.equal(e.status, 409);
  assert.equal(e.problem.code, "SWK-E130");
  return true;
});
await assert.rejects(client.createUser({ body: { name: "", email: "nope" } }), (e) => {
  assert.equal(e.status, 422);
  assert.equal(e.problem.errors[0].path, "name");
  assert.ok(!JSON.stringify(e.body).includes("nope"), "input is never echoed");
  return true;
});
await assert.rejects(client.getUser({ path: { id: 999999 } }), (e) => e instanceof ApiError && e.status === 404);

// PATCH with a nullable field: a missing key keeps the value, `null` clears it, a string replaces it.
// The three states must survive the generated client, the wire and the server.
const patched = await client.updateUser({ path: { id: ada.id }, body: { nickname: "lovelace" } });
assert.equal(patched.nickname, "lovelace", "a string replaces the value");
const kept = await client.updateUser({ path: { id: ada.id }, body: { name: "Ada L." } });
assert.equal(kept.name, "Ada L.");
assert.equal(kept.nickname, "lovelace", "an omitted key keeps the value");
assert.equal((await client.updateUser({ path: { id: ada.id }, body: {} })).nickname, "lovelace", "an empty patch changes nothing");
const cleared = await client.updateUser({ path: { id: ada.id }, body: { nickname: null } });
assert.equal(cleared.nickname, null, "null clears the value");
assert.equal(cleared.name, "Ada L.", "and leaves the other field alone");
assert.equal((await client.getUser({ path: { id: ada.id } })).nickname, null, "the change is stored");
// A field that cannot be cleared is refused rather than silently ignored.
await assert.rejects(client.updateUser({ path: { id: ada.id }, body: { name: null } }), (e) => {
  assert.equal(e.status, 422);
  assert.equal(e.problem.errors[0].path, "name");
  return true;
});
// What the client puts on the wire: `undefined` is dropped, `null` is kept.
const wire = [];
const spy = new Client({
  baseUrl,
  fetch: async (url, init) => {
    wire.push(init.body);
    return fetch(url, init);
  },
});
await spy.updateUser({ path: { id: ada.id }, body: { name: undefined, nickname: null } });
await spy.updateUser({ path: { id: ada.id }, body: { nickname: undefined } });
assert.deepEqual(wire, ['{"nickname":null}', "{}"]);

// 204 resolves to undefined; the resource is gone afterwards.
assert.equal(await client.deleteUser({ path: { id: ada.id } }), undefined);
await assert.rejects(client.getUser({ path: { id: ada.id } }), (e) => e.status === 404);

// AbortSignal is honoured.
const controller = new AbortController();
controller.abort();
await assert.rejects(client.listUsers({}, { signal: controller.signal }), (e) => e.name === "AbortError");

// URL encoding and query serialisation, observed through an injected fetch.
const seen = [];
const probe = new Client({
  baseUrl: baseUrl + "/",
  fetch: async (url, init) => {
    seen.push([String(url), init.method]);
    return new Response("[]", { status: 200, headers: { "content-type": "application/json" } });
  },
});
await probe.listUsers({ query: { limit: 5, offset: null } });
await probe.getUser({ path: { id: 1 } }).catch(() => {});
assert.deepEqual(seen[0], [baseUrl + "/users?limit=5", "GET"], "null/undefined query values are skipped");
console.log("SDK round trip OK");
