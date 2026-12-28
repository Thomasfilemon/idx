import assert from "node:assert/strict";
import test from "node:test";
import { historicalRecords } from "../public/dashboard/history-data.mjs";

test("historical sorting retains chronological moves and omits unavailable comparisons", () => {
  const points = [
    { date: "2026-12-11", close: 6, adjusted_close: 6, volume: 0, indicators: { observations: 4 } },
    { date: "2026-12-14", close: 8, adjusted_close: null, volume: 200, indicators: { observations: 5 } },
    { date: "2026-12-15", close: 7, adjusted_close: 7, volume: null, indicators: { observations: 6 } },
    { date: "2026-12-17", close: 9, adjusted_close: 7, volume: 100, indicators: { observations: 1 } },
    { date: "2026-12-18", close: 9, adjusted_close: 8, volume: 100, provisional: true },
  ];
  const records = (sort, direction) => historicalRecords(points, sort, direction, false)
    .map(({ point, movement }) => [point.date.slice(-2), movement]);
  assert.deepEqual(records(), [["18", 0], ["17", 0], ["15", -1], ["14", 1], ["11", 0]]);
  assert.deepEqual(records("close", -1), [["18", 0], ["17", 0], ["14", 1], ["15", -1], ["11", 0]]);
  assert.deepEqual(records("adjusted_close", 1), [["11", 0], ["17", 0], ["15", -1], ["18", 0], ["14", 1]]);
  assert.deepEqual(records("volume", -1), [["14", 1], ["18", 0], ["17", 0], ["11", 0], ["15", -1]]);
  assert.deepEqual(records("volume", 1), [["11", 0], ["18", 0], ["17", 0], ["14", 1], ["15", -1]]);
  assert.deepEqual(historicalRecords([
    { date: "2026-11-23", close: 7 },
    { date: "2026-12-07", close: 8 },
    { date: "2026-12-14", close: 9 },
  ], undefined, undefined, true).map(record => record.movement), [1, 0, 0]);
});
import { segments } from "../public/dashboard/indicator-series.mjs";
import { createApi, ensureEnvelope } from "../public/dashboard/api.mjs";
import { createFormatting } from "../public/dashboard/format.mjs";
import { createFundamentalsPanel } from "../public/dashboard/fundamentals.mjs";
import { completeOhlc, calendarDay, validHistory, historyGeometry, historyPosition } from "../public/dashboard/history-data.mjs";

test("formatting changes locale without changing Jakarta timezone or null handling", () => {
  const f = createFormatting();
  assert.equal(f.money(1234.5), "Rp1.234,5");
  f.setLocale("en-GB");
  assert.equal(f.money(1234.5), "Rp1,234.5");
  assert.equal(f.money(null), "—");
  assert.match(f.date("2026-11-25T02:00:00Z"), /09:00 WIB/);
});

test("history transforms are pure and preserve calendar gaps and absent volume", () => {
  const points = [
    { date: "2026-02-27", close: 100, volume: null },
    { date: "2026-03-02", close: 110, volume: 100 },
  ];
  assert.equal(calendarDay("2026-02-30"), null);
  assert.equal(validHistory({ symbol: "BBCA", range: "1mo", points, next_before: "bad" }, "BBCA", "1mo"), false);
  assert.equal(validHistory({ symbol: "BBCA", range: "1mo", points }, "BBCA", "1mo"), true);
  assert.equal(validHistory({ symbol: "BBCA", range: "1mo", points: [...points].reverse() }, "BBCA", "1mo"), false);
  assert.equal(validHistory({ symbol: "BBCA", range: "1mo", points: [{ ...points[0], volume: -1 }] }, "BBCA", "1mo"), false);
  const geometry = historyGeometry(points);
  assert.equal(geometry.low, 100);
  assert.equal(geometry.high, 110);
  assert.equal(geometry.pricePath, "M3 110h0.1 M397 6h0.1");
  assert.equal(geometry.volumePath.trim().split("M").length, 2);
  assert.equal(historyPosition(points, points[1]), 397);
});

test("API transport forwards cancellation, including a request aborted before start", async () => {
  const controller = new AbortController();
  controller.abort();
  const api = createApi({ querySelector: () => ({ content: "https://example.test/" }) }, async (url, { signal }) => {
    assert.fail("Unexpected fetch for cancelled request: " + url);
  });
  await assert.rejects(api.get("/api/market", controller.signal), { name: "AbortError" });
  assert.throws(() => ensureEnvelope({ schema: "wrong" }, "idx.market.v1", () => true), /Schema mismatch/);
});

test("candlesticks require observed, coherent prices and accept a genuine flat session", () => {
  const flat = { open: 100, high: 100, low: 100, close: 100 };
  assert.ok(completeOhlc(flat));
  for (const override of [{ low: null }, { open: undefined }, { high: 90 },
    { low: 110 }, { open: Infinity }, { close: 0 }]) {
    assert.equal(completeOhlc({ ...flat, ...override }), false);
  }
});

test("indicator lines split across missing values and calculation resets", () => {
  const points = [20, 21, 1, 20, 21].map((observations, i) => ({
    date: "2026-11-" + (10 + i), indicators: { observations, sma20: observations < 20 ? null : 100 },
  }));
  assert.deepEqual(segments(points, "sma20").map(group => group.length), [2, 2]);
  assert.deepEqual(segments(points, "macd", "line"), []);
});

test("fundamentals cancel and ignore an earlier ticker response, keeping nulls and failures local", async () => {
  const nodes = new Map();
  function makeNode() {
    return {
      hidden: false,
      setAttribute() {},
      addEventListener() {},
      replaceChildren(...children) { this.children = children; },
    };
  }
  const document = {
    createElement: makeNode,
    getElementById(id) {
      if (!nodes.has(id)) nodes.set(id, makeNode());
      return nodes.get(id);
    },
  };
  const requests = [];
  const api = { get: (path, signal) => new Promise((resolve, reject) => {
    requests.push({ path, signal, resolve, reject });
  }) };
  const formatting = createFormatting();
  let symbol = "BBCA";
  const panel = createFundamentalsPanel({ document, api, formatting, tr: (id, en) => en, selectedSymbol: () => symbol });
  const response = (symbol, snapshot, stale = false) =>
    ({ schema: "idx.fundamentals.snapshot.v1", stale, data: { symbol, snapshot } });
  const snapshot = eps => ({
    kind: "historical_pilot", period: "annual", period_end: "2025-12-31",
    market_as_of: "2025-12-30", verified_on: "2026-12-19",
    metrics: { eps_basic_idr_per_share: eps, price_to_book_multiple: null },
    sources: { statements: "https://example.test/report" },
  });

  const earlier = panel.update();
  assert.match(nodes.get("fundamentals-status").textContent, /Loading/);
  assert.equal(panel.update(), undefined);
  symbol = "BBRI";
  const current = panel.update();
  assert.equal(requests[0].signal.aborted, true);
  assert.equal(requests[1].path, "/api/fundamentals?symbol=BBRI");
  requests[1].resolve(response("BBRI", snapshot(398), true));
  await current;
  assert.equal(nodes.get("fundamentals-eps").textContent, "Rp398");
  assert.equal(nodes.get("fundamentals-pb").textContent, "—");
  assert.match(nodes.get("fundamentals-status").textContent, /stale/);
  requests[0].resolve(response("BBCA", snapshot(467)));
  await earlier;
  assert.equal(nodes.get("fundamentals-eps").textContent, "Rp398");

  symbol = "UNVR";
  const missing = panel.update();
  assert.equal(nodes.get("fundamentals-data").hidden, true);
  requests[2].resolve(response("UNVR", null));
  await missing;
  assert.match(nodes.get("fundamentals-status").textContent, /No fundamentals snapshot/);

  const retry = panel.update(true);
  requests[3].reject(new Error("HTTP 503"));
  await retry;
  assert.equal(nodes.get("fundamentals-data").hidden, true);
  assert.equal(nodes.get("fundamentals-retry").hidden, false);
  assert.match(nodes.get("fundamentals-status").textContent, /Could not load/);
});

import { createLiveFundamentalsPanel } from "../public/dashboard/fundamentals-live.mjs";

test("public reports follow the selected equity and ignore late ticker responses", async () => {
  const nodes = new Map();
  const document = { getElementById(id) {
    if (!nodes.has(id)) nodes.set(id, {
      setAttribute() {}, addEventListener(_, callback) { this.click = callback; },
    });
    return nodes.get(id);
  } };
  const get = name => document.getElementById("live-fundamentals-" + name);
  const requests = [];
  const api = { get: (path, signal) => new Promise((resolve, reject) =>
    requests.push({ path, signal, resolve, reject })) };
  let symbol = "pwon.jk";
  const formatting = createFormatting();
  formatting.setLocale("en-GB");
  const panel = createLiveFundamentalsPanel({ document, api, formatting,
    tr: (_, en) => en, selectedSymbol: () => symbol });
  const response = (symbol, extra = {}) => ({
    schema: "idx.fundamentals.v1", provider: "fixture", fetched_at: "2026-12-20T01:00:00Z",
    cached: true, stale: true, data: { symbol, currency: "IDR",
      valuation: { market_cap: 1200000000000, pe_trailing: 15, price_to_book: 2.5 },
      per_share: { eps_ttm: 0 }, profitability: { roe_pct: 12.5, roa_pct: 3 },
      dividend: { yield_pct: 2 }, health: { debt_to_equity: 0.6 },
      sources: ["fixture:summary"], ...extra }
  });
  panel.update();
  assert.equal(requests.length, 1);
  const earlier = requests[0];
  assert.equal(earlier.path, "/api/fundamentals/live?symbol=PWON");
  symbol = "SIDO";
  panel.update();
  assert.equal(earlier.signal.aborted, true);
  assert.equal(requests.length, 2);
  assert.equal(requests[1].path, "/api/fundamentals/live?symbol=SIDO");
  earlier.resolve(response("PWON"));
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(get("data").hidden, true);
  requests[1].resolve(response("SIDO"));
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(get("data").hidden, false);
  assert.equal(get("cap").textContent, "1.2 tn IDR");
  assert.equal(get("eps").textContent, "0");
  assert.equal(get("pb").textContent, "2.5×");
  assert.equal(get("roe").textContent, "12.5%");
  assert.equal(get("de").textContent, "0.6×");
  assert.match(get("currencies").textContent, /Financial statement currency: Not reported/);
  assert.match(get("period").textContent, /Not reported/);
  assert.match(get("comparability").textContent, /unverified/);
  assert.match(get("status").textContent, /stale/);
  assert.match(get("source").textContent, /fixture:summary/);
  assert.match(get("fetched").textContent, /08:00 WIB/);
  requests[0].resolve(response("BBCA"));
  await earlier;
  assert.equal(get("data").hidden, false);

  const mixed = get("load").click();
  requests[2].resolve(response("SIDO", { financial_currency: "USD", per_share: {} }));
  await mixed;
  assert.equal(get("eps").textContent, "N/A");
  assert.equal(get("pb").textContent, "N/A");
  assert.match(get("status").textContent, /Some metrics are unavailable/);
  assert.match(get("comparability").textContent, /mismatched currencies/);
  const wrong = get("load").click();
  requests[3].resolve(response("BBCA"));
  await wrong;
  assert.match(get("status").textContent, /Refresh failed/);
  assert.equal(get("pb").textContent, "N/A");
  const busy = get("load").click();
  assert.match(get("status").textContent, /Loading/);
  assert.doesNotMatch(get("status").textContent, /failed|busy/);
  requests[4].reject(Object.assign(new Error("HTTP 503"), { status: 503, code: "fundamentals_busy" }));
  await busy;
  assert.match(get("status").textContent, /service is busy/);
  assert.equal(get("load").disabled, false);
  const timeout = get("load").click();
  requests[5].reject(Object.assign(new Error("HTTP 504"), { status: 504 }));
  await timeout;
  assert.match(get("status").textContent, /timed out/);
  const disabled = get("load").click();
  requests[6].reject(Object.assign(new Error("HTTP 404"), { status: 404, code: "fundamentals_disabled" }));
  await disabled;
  assert.match(get("status").textContent, /currently disabled/);
  assert.equal(get("data").hidden, true);
  assert.equal(get("load").disabled, true);
  await get("load").click();
  assert.equal(requests.length, 7);
  symbol = "ZZZZ";
  panel.update();
  requests[7].reject(Object.assign(new Error("HTTP 400"), { status: 400, code: "fundamentals_unsupported" }));
  await Promise.resolve();
  await Promise.resolve();
  assert.match(get("status").textContent, /Select an IDX-listed equity/);
  assert.equal(get("load").disabled, true);
  assert.equal(get("data").hidden, true);
  await get("load").click();
  symbol = "^JKSE";
  panel.update();
  assert.equal(requests.length, 8);
});
