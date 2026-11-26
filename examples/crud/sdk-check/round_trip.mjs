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
