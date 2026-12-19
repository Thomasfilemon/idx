import assert from "node:assert/strict";
import test from "node:test";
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
    assert.equal(url, "https://example.test/api/market");
    assert.equal(signal.aborted, true);
    throw signal.reason;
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
