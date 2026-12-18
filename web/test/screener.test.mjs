import test from "node:test";
import assert from "node:assert/strict";
import { screenParams } from "../public/dashboard/screener.mjs";

test("limited screener ignores unsupported fields and uses the shared Rust DSL", () => {
  const input = new URLSearchParams({ price: "", chg: "-2.5", mcap: "1000000000000", pe: "10", sort: "pe", direction: "asc" });
  const query = screenParams(input);
  assert.equal(query.get("filter"), "chg>=-2.5");
  assert.equal(query.get("sort"), "price");
  assert.equal(query.get("ascending"), "true");
  assert.equal(query.get("limit"), "25");
});

test("screener defaults to descending price and retains zero thresholds", () => {
  const query = screenParams(new URLSearchParams({ chg: "0" }));
  assert.equal(query.get("sort"), "price");
  assert.equal(query.get("ascending"), "false");
  assert.equal(query.get("filter"), "chg>=0");
});
