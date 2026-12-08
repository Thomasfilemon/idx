import test from "node:test";
import assert from "node:assert/strict";
import { screenParams } from "../public/dashboard/screener.mjs";

test("screener builds quote filters using the shared Rust DSL", () => {
  const input = new URLSearchParams({ price: "", chg: "-2.5", mcap: "1000000000000", pe: "10", sort: "pe", direction: "asc" });
  const query = screenParams(input);
  assert.equal(query.get("filter"), "chg>=-2.5,mcap>=1000000000000,pe>0,pe<=10");
  assert.equal(query.get("sort"), "pe");
  assert.equal(query.get("ascending"), "true");
  assert.equal(query.get("limit"), "25");
});

test("screener defaults to descending market cap and retains zero thresholds", () => {
  const query = screenParams(new URLSearchParams({ chg: "0" }));
  assert.equal(query.get("sort"), "mcap");
  assert.equal(query.get("ascending"), "false");
  assert.equal(query.get("filter"), "chg>=0");
});
