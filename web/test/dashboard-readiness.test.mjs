import assert from "node:assert/strict";
import test from "node:test";
import { createApi } from "../public/dashboard/api.mjs";
import { readHealth } from "../public/dashboard/readiness.mjs";

const document = { querySelector: () => ({ content: "https://api.example.test" }) };
const healthy = () => Response.json({ ok: true, service: "idx-api" });
const flush = () => new Promise(resolve => setImmediate(resolve));

function withClock(t) {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 10_000 });
  return async ms => {
    t.mock.timers.tick(ms);
    await flush();
  };
}

test("one health loop recovers automatically after a network error and Retry-After", async t => {
  const advance = withClock(t);
  const states = [], calls = [];
  let probes = 0;
  const api = createApi(document, async (url, options) => {
    calls.push(new URL(url).pathname);
    if (!url.endsWith("/healthz")) return Response.json({ result: url });
    assert.equal(options.cache, "no-store");
    assert.equal(options.redirect, "manual");
    probes++;
    if (probes === 1) throw new TypeError("Failed to fetch");
    if (probes === 2) return new Response(null, { status: 503, headers: { "Retry-After": "3" } });
    return healthy();
  }, state => states.push(state), { now: Date.now });
  const data = Promise.all([api.get("/api/market"), api.get("/api/history?symbol=BBCA")]);
  await flush();
  assert.deepEqual(calls, ["/healthz"]);
  await advance(1_000);
  await advance(2_999);
  assert.deepEqual(calls, ["/healthz", "/healthz"]);
  await advance(1);
  await data;
  assert.deepEqual(calls, ["/healthz", "/healthz", "/healthz", "/api/market", "/api/history"]);
  assert.deepEqual(states, ["checking", "ready"]);
});

test("health validation rejects a wrong service, generic HTML, redirects and permanent errors", async () => {
  for (const response of [Response.json({ ok: true, service: "other" }),
    new Response("<html>Home</html>", { headers: { "Content-Type": "text/html" } }),
    Response.redirect("https://api.example.test/help"),
    new Response(null, { status: 404 }),
    new Response(null, { status: 401 })]) {
    await assert.rejects(readHealth(response), { reason: "invalid-response" });
  }
  await assert.rejects(readHealth(new Response(null, { status: 429 })), { reason: "rate-limited" });
  assert.equal(await readHealth(new Response(null, { status: 429, headers: { "Retry-After": "10" } })), 10_000);
  assert.equal(await readHealth(new Response(null, {
    status: 502, headers: { "Retry-After": new Date(Date.now() + 8_000).toUTCString() },
  })) >= 7_000, true);
  assert.equal(await readHealth(new Response("<html>Render: this service is waking up</html>", {
    headers: { "Content-Type": "text/html" },
  })), 0);
});

test("startup deadline also bounds a stuck probe, and manual reset starts a new attempt", async t => {
  const advance = withClock(t);
  const states = [];
  let probes = 0;
  const api = createApi(document, async (url, { signal }) => {
    if (!url.endsWith("/healthz")) return Response.json({ ready: true });
    if (++probes === 1) {
      return new Promise((_, reject) => signal.addEventListener("abort", () => reject(signal.reason), { once: true }));
    }
    return healthy();
  }, (state, error) => states.push(error?.reason ?? state),
  { now: Date.now, deadlineMs: 2_000 });
  const request = assert.rejects(api.get("/api/market"), { reason: "timeout" });
  await advance(2_000);
  await request;
  await assert.rejects(api.get("/api/quote"), { reason: "timeout" });
  assert.equal(probes, 1);
  api.readiness.reset();
  assert.deepEqual(await api.get("/api/market"), { ready: true });
  assert.deepEqual(states, ["checking", "timeout", "checking", "ready"]);
});

test("Retry-After outlives the startup deadline and applies to a manual retry", async t => {
  const advance = withClock(t);
  let probes = 0;
  const api = createApi(document, async () => {
    probes++;
    return new Response(null, { status: 429, headers: { "Retry-After": "4" } });
  }, () => {}, { now: Date.now, deadlineMs: 2_500 });
  const first = assert.rejects(api.readiness.start(), { reason: "timeout" });
  await flush();
  await advance(2_500);
  await first;
  api.readiness.reset();
  const second = assert.rejects(api.readiness.start(), { reason: "timeout" });
  await advance(1_499);
  assert.equal(probes, 1);
  await advance(1);
  assert.equal(probes, 2);
  await advance(1_000);
  await second;
});

test("switching tickers cancels only the old caller and catalog loads independently", async () => {
  let release;
  const prime = new Promise(resolve => { release = resolve; });
  const calls = [];
  const api = createApi(document, async url => {
    calls.push(url);
    return url.endsWith("/healthz") ? prime : Response.json({ url });
  });
  const old = new AbortController();
  const stale = assert.rejects(api.get("/api/history?symbol=BBCA", old.signal), { name: "AbortError" });
  old.abort();
  const current = api.get("/api/history?symbol=TLKM");
  await api.get("./issuer-catalog.json", undefined, "");
  await stale;
  assert.deepEqual(calls, ["https://api.example.test/healthz", "./issuer-catalog.json"]);
  release(healthy());
  assert.match((await current).url, /TLKM$/);
  assert.equal(calls.length, 3);
});

test("navigation aborts the shared active probe and a restored page can recover", async () => {
  let probes = 0;
  let firstSignal;
  const api = createApi(document, async (url, { signal }) => {
    if (!url.endsWith("/healthz")) return Response.json({ ready: true });
    if (++probes !== 1) return healthy();
    firstSignal = signal;
    return new Promise((_, reject) => signal.addEventListener("abort", () => reject(signal.reason), { once: true }));
  });
  const pending = assert.rejects(api.get("/api/history"), { name: "AbortError" });
  assert.equal(api.readiness.cancel(), true);
  assert.equal(firstSignal.aborted, true);
  await pending;
  assert.deepEqual(await api.get("/api/history"), { ready: true });
});

test("warm startup makes one immediate probe and preserves endpoint-specific provider and rate failures", async () => {
  const calls = [];
  const api = createApi(document, async url => {
    calls.push(new URL(url).pathname);
    if (url.endsWith("/healthz")) return healthy();
    if (url.endsWith("/api/market")) {
      return Response.json({ error: { code: "provider_unavailable" } }, { status: 503 });
    }
    return Response.json({ error: { code: "rate_limited" } }, { status: 429 });
  });
  await assert.rejects(api.get("/api/market"), { status: 503, code: "provider_unavailable" });
  await assert.rejects(api.get("/api/quote"), { status: 429, code: "rate_limited" });
  assert.deepEqual(calls, ["/healthz", "/api/market", "/api/quote"]);
});
