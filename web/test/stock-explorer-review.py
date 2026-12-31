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

from playwright.sync_api import Error, expect, sync_playwright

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
        for width in (320, 360, 390, 430, 768, 1440):
            for lang in ("id", "en"):
                page = browser.new_page(viewport={"width": width, "height": 844 if width < 500 else 900},
                                        device_scale_factor=1, is_mobile=width < 500, has_touch=width < 500,
                                        reduced_motion="reduce")
                requests = []
                errors = []
                defer_bbri = False
                pending = []
                page.on("pageerror", lambda error: errors.append(str(error)))

                def serve(route):
                    parts = urlsplit(route.request.url)
                    if parts.netloc != "127.0.0.1:8765":
                        route.abort()
                        return
                    path = parts.path
                    query = parse_qs(parts.query)
                    symbol = query.get("symbol", ["BBCA"])[0]
                    # Deliberately different fixture values expose cross-symbol stale renders.
                    offset = {"BBRI": -2000, "TLKM": -3000}.get(symbol, 0)
                    def reply(payload):
                        if defer_bbri and symbol == "BBRI" and path.startswith("/api/"):
                            pending.append((route, payload))
                        else:
                            route.fulfill(json=payload)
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
                        if offset:
                            data["points"] = [{**point, **{key: point[key] + offset for key in
                                ("open", "close", "high", "low", "adjusted_close")}} for point in data["points"]]
                        if data["range"] == "all":
                            data["interval"] = "1wk"
                            data["points"] = [point for point in data["points"] if date.fromisoformat(point["date"]).weekday() == 0]
                        reply({"schema": "idx.daily-history.v1", **meta, "data": data})
                    elif path == "/api/fundamentals":
                        requests.append(path)
                        reply({"schema": "idx.fundamentals.snapshot.v1", **meta,
                            "data": {"symbol": symbol, "snapshot": {"kind": "historical_pilot", "period": "annual",
                                "period_end": "2025-12-31", "market_as_of": "2025-12-30", "verified_on": "2026-12-19",
                                "metrics": {"eps_basic_idr_per_share": 398 + offset // 100, "pe_fiscal_close_multiple": 9.2,
                                            "price_to_book_multiple": None, "market_cap_idr": 554710000000000},
                                "sources": {"statements": "https://example.test/filing"}}}})
                    elif path == "/api/fundamentals/live":
                        requests.append(path)
                        reply({"schema": "idx.fundamentals.v1", **meta,
                            "data": {"symbol": symbol, "currency": "IDR", "valuation": {"market_cap": 1230000000000000,
                                "pe_trailing": 10, "price_to_book": 2}, "per_share": {"eps_ttm": 100 + offset // 100},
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
                # The baseline and candidate use equivalent existing watchlist actions.
                quick = page.locator("#watchlist-quick-switch")
                has_quick = quick.count() > 0
                mobile = width <= 900
                disclosure = page.locator("#watchlist-disclosure")
                view_all = page.locator("#watchlist-view-all")
                page.evaluate("window.scrollTo(0, 0)")
                if has_quick and mobile:
                    expect(quick).to_be_visible()
                    expect(quick.locator('[aria-pressed="true"]')).to_have_text("BBCA")
                    expect(view_all).to_have_text("Lihat semua" if lang == "id" else "View all")
                    expect(view_all).to_have_attribute("aria-expanded", "false")
                    expect(page.locator("#stocks")).to_be_hidden()
                    assert quick.bounding_box()["y"] < page.locator(".quote-summary").bounding_box()["y"]
                    before = requests.copy()
                    view_all.click()
                    expect(view_all).to_have_text("Tutup" if lang == "id" else "Close")
                    expect(page.locator("#stocks")).to_be_visible()
                    if width == 390 and lang == "id":
                        page.evaluate("window.scrollTo(0, 0)")
                        page.screenshot(path=args.screenshots / "390-id-expanded.png")
                    view_all.click()
                    assert requests == before
                    choose = lambda symbol: quick.locator(f'[data-quick-symbol="{symbol}"]')
                else:
                    if has_quick:
                        expect(quick).to_be_hidden()
                        assert page.locator("#watchlist-panel").bounding_box()["x"] > chart.bounding_box()["x"]
                    if mobile:
                        disclosure.locator("summary").click()
                    choose = lambda symbol: page.locator(f'#stocks [data-ticker="{symbol}"]')
                before = len(requests)
                if width < 500:
                    choose("BBRI").tap()
                else:
                    choose("BBRI").click()
                expect(page.locator("#detail-title")).to_have_text("BBRI")
                expect(page.locator("#detail-price")).to_have_text("Rp3.800" if lang == "id" else "Rp3,800")
                expect(page.locator("#fundamentals-eps")).to_have_text("Rp378")
                expect(page.locator("#live-fundamentals-data")).to_be_visible()
                expect(chart).to_be_visible()
                expect(choose("BBRI")).to_have_attribute("aria-pressed", "true")
                assert sorted(requests[before:]) == ["/api/fundamentals", "/api/fundamentals/live", "/api/history"], requests[before:]
                result["watched_switch_requests"] = requests[before:]
                before = requests.copy()
                choose("BBRI").click()
                assert requests == before
                result["same_stock_dedup"] = True

                if has_quick and width == 390 and lang == "en":
                    page.locator('#history-range [data-range="3mo"]').click()
                    expect(chart).to_be_visible()
                    page.locator("#history-style").select_option("line")
                    page.locator('#indicator-controls input[value="sma50"]').check()
                    # Switch while three requests for the intermediate symbol are held.
                    choose("BBCA").click()
                    expect(page.locator("#fundamentals-eps")).to_have_text("Rp398")
                    expect(chart).to_be_visible()
                    defer_bbri = True
                    choose("BBRI").tap()
                    for _ in range(40):
                        if len(pending) == 3:
                            break
                        page.wait_for_timeout(25)
                    assert len(pending) == 3, len(pending)
                    choose("TLKM").tap()
                    expect(page.locator("#detail-price")).to_have_text("Rp2,820")
                    expect(page.locator("#fundamentals-eps")).to_have_text("Rp368")
                    expect(page.locator("#live-fundamentals-eps")).to_have_text("70")
                    expect(chart).to_be_visible()
                    for held_route, payload in pending:
                        try:
                            held_route.fulfill(json=payload)
                        except Error as error:
                            # Chromium may have already cancelled the intercepted request.
                            if "Invalid InterceptionId" not in str(error) and "Request is already handled" not in str(error):
                                raise
                    defer_bbri = False
                    page.wait_for_timeout(100)
                    expect(page.locator("#detail-title")).to_have_text("TLKM")
                    expect(page.locator("#chart-symbol")).to_have_text("TLKM")
                    expect(page.locator("#fundamentals-eps")).to_have_text("Rp368")
                    expect(page.locator("#live-fundamentals-eps")).to_have_text("70")
                    page.locator("#history-point").evaluate("el => { el.value = el.max; el.dispatchEvent(new Event('input')); }")
                    expect(page.locator("#history-rows tr").first.locator("td").nth(1)).to_contain_text(f"{points[-1]['close'] - 3000:,}")
                    expect(page.locator("#history-observation-close")).to_have_text(f"Rp{points[-1]['close'] - 3000:,}")
                    expect(page.locator("#history-style")).to_have_value("line")
                    expect(page.locator('#indicator-controls input[value="sma50"]')).to_be_checked()
                    expect(page.locator('#history-range [data-range="3mo"]')).to_have_attribute("aria-pressed", "true")
                    assert parse_qs(urlsplit(page.url).query) == {"symbol": ["TLKM"], "range": ["3mo"]}
                    page.go_back()
                    expect(choose("BBRI")).to_have_attribute("aria-pressed", "true")
                    expect(page.locator("#fundamentals-eps")).to_have_text("Rp378")
                    page.go_forward()
                    expect(choose("TLKM")).to_have_attribute("aria-pressed", "true")
                    expect(page.locator("#fundamentals-eps")).to_have_text("Rp368")
                    result["rapid_switch_and_preferences"] = True
                    # Add real catalogue tickers via the existing manual watchlist form.
                    view_all.click()
                    page.locator("#explorer-search").fill("BBCA")
                    expect(page.locator("#stocks button")).to_have_count(1)
                    expect(quick.locator("button")).to_have_count(3)
                    page.locator("#explorer-search").fill("")
                    page.locator("#explorer-sort").select_option("price")
                    expect(page.locator("#stocks button").first).to_have_attribute("data-ticker", "BBCA")
                    for symbol in ("BMRI", "ASII", "UNVR", "ICBP", "INDF"):
                        page.locator("#symbol").fill(symbol)
                        page.locator("#add").click()
                        expect(page.locator("#detail-title")).to_have_text(symbol)
                        expect(page.locator("#fundamentals-data")).to_be_visible()
                    expect(quick.locator("button")).to_have_count(8)
                    view_all.click()
                    page.evaluate("window.scrollTo(0, 0)")
                    page.wait_for_timeout(100)
                    assert quick.evaluate("el => el.scrollWidth > el.clientWidth && el.scrollLeft > 0")
                    assert quick.evaluate("""el => {
                        const b = el.querySelector('[aria-pressed=true]').getBoundingClientRect();
                        const r = el.getBoundingClientRect();
                        return b.left >= r.left && b.right <= r.right;
                    }""")
                    page.screenshot(path=args.screenshots / "390-en-long-watchlist.png")
                    # Real touch swipe within the strip only.
                    box = quick.bounding_box()
                    before = requests.copy()
                    left = quick.evaluate("el => el.scrollLeft")
                    x, y = box["x"] + 40, box["y"] + box["height"] / 2
                    touch("touchStart", [(x, y)])
                    for step in range(1, 8):
                        touch("touchMove", [(x + step * 23, y)])
                    touch("touchEnd", [])
                    page.wait_for_timeout(250)
                    assert quick.evaluate("el => el.scrollLeft") < left
                    assert requests == before
                    assert page.evaluate("document.documentElement.scrollWidth") == width
                    # A watched ticker selected through the full manager must be
                    # revealed even when that chip was offscreen.
                    quick.evaluate("el => el.scrollLeft = el.scrollWidth")
                    view_all.click()
                    page.locator('#stocks [data-ticker="BBCA"]').click()
                    expect(choose("BBCA")).to_have_attribute("aria-pressed", "true")
                    expect(page.locator("#fundamentals-eps")).to_have_text("Rp398")
                    assert quick.evaluate("el => el.scrollLeft <= 3")
                    view_all.click()
                    # Catalogue selection outside watchlist never adds it implicitly.
                    page.locator("#issuer-query").fill("PWON")
                    page.locator("#issuer-search button[type=submit]").click()
                    page.locator("#issuer-results button").first.click()
                    expect(page.locator("#detail-title")).to_have_text("PWON")
                    expect(quick.locator('[aria-pressed="true"]')).to_have_count(0)
                    expect(page.locator("#watchlist-toggle")).to_have_attribute("aria-pressed", "false")
                    expect(page.locator("#fundamentals-data")).to_be_visible()
                    expect(quick.locator("button")).to_have_count(8)
                    before = requests.copy()
                    page.locator("#watchlist-toggle").click()
                    expect(choose("PWON")).to_have_attribute("aria-pressed", "true")
                    page.locator("#watchlist-toggle").click()
                    assert requests == before
                    # Full management uses the same DOM across the responsive breakpoint.
                    page.set_viewport_size({"width": 1440, "height": 900})
                    expect(quick).to_be_hidden()
                    expect(page.locator("#stocks")).to_be_visible()
                    page.set_viewport_size({"width": 390, "height": 844})
                    expect(quick).to_be_visible()
                    expect(view_all).to_have_attribute("aria-expanded", "false")
                    for symbol in ("BBCA", "BBRI", "TLKM", "BMRI", "ASII", "UNVR", "ICBP", "INDF"):
                        choose(symbol).click()
                        expect(page.locator("#fundamentals-data")).to_be_visible()
                        page.locator("#watchlist-toggle").click()
                    expect(quick).to_be_hidden()
                    expect(page.locator("#watchlist-quick-empty")).to_have_text("Your watchlist is empty.")
                    expect(page.locator("#watchlist-quick-empty")).to_be_visible()
                    view_all.click()
                    expect(page.locator("#add-stock")).to_be_visible()
                    page.screenshot(path=args.screenshots / "390-en-empty-watchlist.png")
                    result["touch_scroll_long_list_empty_and_resize"] = True
                assert not errors, errors
                results.append(result)
                print(result, flush=True)
                page.close()
        browser.close()
        (args.screenshots / "results.json").write_text(json.dumps(results, indent=2))
