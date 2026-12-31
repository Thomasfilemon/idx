"""Compare real generated Stock Explorer pages with deterministic offline fixtures.

Run against either worktree: python web/test/stock-explorer-review.py --root /path/to/repo
    --chrome /path/to/chrome --screenshots /path/to/output
"""
import argparse
from datetime import date, timedelta
from pathlib import Path
import json
import subprocess
import sys
import tempfile
from urllib.parse import urlsplit, parse_qs

from playwright.sync_api import expect, sync_playwright

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
parser.add_argument("--chrome")
parser.add_argument("--screenshots", type=Path, required=True)
args = parser.parse_args()
public = args.root / "web/public"
args.screenshots.mkdir(parents=True, exist_ok=True)
now = "2026-12-18T09:00:00Z"
meta = {"provider": "fixture", "fetched_at": now, "cached": True, "stale": False}
site = "http://127.0.0.1:8765"
quotes = [
    {"symbol": symbol, "name": name, "price": price, "change": change, "change_pct": percent,
     "volume": 187284500, "market_time": now}
    for symbol, name, price, change, percent in [
        ("BBCA", "PT Bank Central Asia Tbk", 5975, 375, 6.7),
        ("BBRI", "PT Bank Rakyat Indonesia (Persero) Tbk", 3800, -50, -1.3),
        ("TLKM", "PT Telkom Indonesia (Persero) Tbk", 2820, 0, 0),
    ]
]
dates = [date(2026, 11, 19) + timedelta(days=i) for i in range(30)]
dates = [d for d in dates if d.weekday() < 5]
points = [{"date": d.isoformat(), "open": 5700 + (i * 13) % 300,
           "close": 5600 + (i * 71) % 550, "high": 6200 + i * 3, "low": 5500,
           "volume": 90000000 + i * 5100000, "adjusted_close": 5600 + (i * 71) % 550,
           "indicators": {"observations": 240 + i, "sma20": 5700 + i * 8,
                          "sma50": 5650 + i * 5, "sma200": 5400 + i * 3,
                          "ema20": 5750 + i * 7, "rsi14": 60, "macd": {"line": 5, "signal": 2, "histogram": 3}}}
          for i, d in enumerate(dates)]

with tempfile.TemporaryDirectory() as directory:
    pages = Path(directory)
    subprocess.run([sys.executable, public.parent / "scripts/dashboard-pages.py", pages, "--loopback-api"], check=True)
    catalog = subprocess.check_output([sys.executable, public.parent / "scripts/issuer-catalog.py"])
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(executable_path=args.chrome)
        results = []
        for width in (360, 390, 430, 768, 1440):
            for lang in ("id", "en"):
                page = browser.new_page(viewport={"width": width, "height": 844 if width < 500 else 900},
                                        device_scale_factor=1, is_mobile=width < 500, has_touch=width < 500,
                                        reduced_motion="reduce")
                requests = []
                errors = []
                page.on("pageerror", lambda error: errors.append(str(error)))

                def serve(route):
                    parts = urlsplit(route.request.url)
                    if parts.netloc != "127.0.0.1:8765":
                        route.abort()
                        return
                    path = parts.path
                    query = parse_qs(parts.query)
                    symbol = query.get("symbol", ["BBCA"])[0]
                    if path == "/healthz":
                        route.fulfill(json={"ok": True, "service": "idx-api"})
                    elif path == "/api/quote":
                        requests.append(path)
                        route.fulfill(json={"schema": "idx.quotes.v1", **meta, "data": quotes})
                    elif path == "/api/history":
                        requests.append(path + ("?before" if "before" in query else ""))
                        data = {"symbol": symbol, "range": query["range"][0], "currency": "IDR",
                                "calculation": {"method": "idx.technical.v2", "basis": "close"},
                                "points": points if "before" not in query else [], "next_before": dates[0].isoformat() if "before" not in query else None}
                        if data["range"] == "all":
                            data["interval"] = "1wk"
                            data["points"] = [point for point in data["points"] if date.fromisoformat(point["date"]).weekday() == 0]
                        route.fulfill(json={"schema": "idx.daily-history.v1", **meta, "data": data})
                    elif path == "/api/fundamentals":
                        requests.append(path)
                        route.fulfill(json={"schema": "idx.fundamentals.snapshot.v1", **meta,
                            "data": {"symbol": symbol, "snapshot": {"kind": "historical_pilot", "period": "annual",
                                "period_end": "2025-12-31", "market_as_of": "2025-12-30", "verified_on": "2026-12-19",
                                "metrics": {"eps_basic_idr_per_share": 398, "pe_fiscal_close_multiple": 9.2,
                                            "price_to_book_multiple": None, "market_cap_idr": 554710000000000},
                                "sources": {"statements": "https://example.test/filing"}}}})
                    elif path == "/api/fundamentals/live":
                        requests.append(path)
                        route.fulfill(json={"schema": "idx.fundamentals.v1", **meta,
                            "data": {"symbol": symbol, "currency": "IDR", "valuation": {"market_cap": 1230000000000000,
                                "pe_trailing": 10, "price_to_book": 2}, "per_share": {"eps_ttm": 100},
                                "profitability": {"roe_pct": 15, "roa_pct": 2.5}, "dividend": {"yield_pct": 0},
                                "health": {"debt_to_equity": 0.6}, "sources": ["fixture:summary"]}})
                    elif path == "/issuer-catalog.json":
                        route.fulfill(body=catalog, content_type="application/json")
                    elif path == "/stock.html":
                        route.fulfill(body=(pages / "stock.html").read_bytes(), content_type="text/html")
                    elif path in ("/dashboard.css", "/dashboard.js") or path.startswith("/dashboard/"):
                        mime = "text/css" if path.endswith(".css") else "application/javascript"
                        route.fulfill(body=(public / path.lstrip("/")).read_bytes(), content_type=mime)
                    else:
                        route.abort()

                page.route("**/*", serve)
                page.goto(site + "/stock.html?symbol=BBCA&range=1mo")
                page.locator("#dashboard-language").select_option(lang)
                expect(page.locator("#financial-chart canvas").first).to_be_visible()
                expect(page.locator("#live-fundamentals-data")).to_be_visible()
                expect(page.locator("#fundamentals-data")).to_be_visible()
                page.evaluate("window.scrollTo(0, 0)")
                page.screenshot(path=args.screenshots / f"{width}-{lang}.png")
                page.locator("#history-records-summary").click()
                page.evaluate("window.scrollTo(0, 0)")
                page.screenshot(path=args.screenshots / f"{width}-{lang}-full.png", full_page=True)
                chart = page.locator("#financial-chart")
                chart_top = chart.evaluate("el => el.getBoundingClientRect().top + scrollY")
                refined = page.locator("#history-range button").count() > 0
                result = {"width": width, "lang": lang, "chart_top": round(chart_top),
                          "page_width": page.evaluate("document.documentElement.scrollWidth"), "requests": requests.copy()}
                if refined:
                    assert result["page_width"] == width
                    assert chart_top < (844 if width < 500 else 900)
                    assert page.locator("#history-range button").count() == 7
                    assert page.locator("#history-range").evaluate("el => el.scrollWidth <= el.clientWidth")
                    assert page.locator(".site-header").evaluate("el => el.scrollWidth <= el.clientWidth")
                if width == 1440 and lang == "en":
                    chart.scroll_into_view_if_needed()
                    rect = chart.bounding_box()
                    page.mouse.move(rect["x"] + rect["width"] * .30, rect["y"] + rect["height"] * .40)
                    if refined:
                        expect(page.locator("#history-observation-date")).not_to_have_text(points[-1]["date"])
                        page.mouse.move(2, 2)
                        expect(page.locator("#history-observation-date")).to_have_text(points[-1]["date"])
                        page.locator("#manual-observation summary").click()
                        page.locator("#history-point").press("Home")
                        expect(page.locator("#history-observation-date")).to_have_text(points[0]["date"])
                        expect(page.locator("#detail-price")).to_have_text("Rp5,975")
                        assert requests == result["requests"]
                    chart.hover()
                    before = requests.count("/api/history?before")
                    page.mouse.wheel(0, 300)
                    page.wait_for_timeout(350)
                    result["wheel_history_requests"] = requests.count("/api/history?before") - before
                    if refined:
                        assert result["wheel_history_requests"] == 0
                if refined and width == 390 and lang == "en":
                    # Real Chromium touch events, not synthetic DOM click handlers.
                    chart.scroll_into_view_if_needed()
                    rect = chart.bounding_box()
                    cdp = page.context.new_cdp_session(page)
                    x, y = rect["x"] + rect["width"] * .35, rect["y"] + rect["height"] * .6
                    def touch(kind, coords):
                        cdp.send("Input.dispatchTouchEvent", {"type": kind,
                            "touchPoints": [{"x": px, "y": py} for px, py in coords]})
                    old_requests = requests.count("/api/history?before")
                    old_scroll = page.evaluate("scrollY")
                    touch("touchStart", [(x, y)])
                    for step in range(1, 7):
                        touch("touchMove", [(x, y - 15 * step)])
                    touch("touchEnd", [])
                    page.wait_for_timeout(200)
                    assert page.evaluate("scrollY") > old_scroll
                    assert requests.count("/api/history?before") == old_requests
                    result["vertical_touch_scroll"] = True
                    chart.scroll_into_view_if_needed()
                    rect = chart.bounding_box()
                    x, y = rect["x"] + rect["width"] * .22, rect["y"] + rect["height"] * .5
                    touch("touchStart", [(x, y)])
                    for step in range(1, 7):
                        touch("touchMove", [(x + 14 * step, y)])
                    touch("touchEnd", [])
                    page.wait_for_timeout(250)
                    assert requests.count("/api/history?before") == old_requests + 1
                    result["horizontal_touch_history"] = True
                if refined and width == 1440 and lang == "en":
                    for code in ("3w", "3mo", "ytd", "1y", "3y", "all", "1mo"):
                        before = requests.count("/api/history")
                        button = page.locator(f'#history-range [data-range="{code}"]')
                        button.press("Enter")
                        expect(button).to_have_attribute("aria-pressed", "true")
                        expect(chart).to_be_visible()
                        expect(page.locator("#history-interval")).to_have_text("Weekly" if code == "all" else "Daily")
                        assert parse_qs(urlsplit(page.url).query)["range"] == [code]
                        assert requests.count("/api/history") == before + 1
                        button.press("Enter")
                        assert requests.count("/api/history") == before + 1
                    result["all_ranges_and_same_range_dedup"] = True
                assert not errors, errors
                results.append(result)
                print(result, flush=True)
                page.close()
        browser.close()
        (args.screenshots / "results.json").write_text(json.dumps(results, indent=2))
