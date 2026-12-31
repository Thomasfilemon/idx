"""Run with Python Playwright and Chrome to check the dashboard and capture review screenshots."""

import argparse
import subprocess
import tempfile
from datetime import date, timedelta
from urllib.parse import urlsplit, parse_qs
import sys
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


PUBLIC = Path(__file__).resolve().parents[1] / "public"
SITE = "https://idx-dashboard.test"
NOW = "2026-11-20T09:14:59Z"
API = "https://idx-api-1bd1.onrender.com"
CATALOG = subprocess.check_output([sys.executable, str(PUBLIC.parent / "scripts/issuer-catalog.py")])
OPTIONS = {"provider": "fixture", "fetched_at": NOW, "cached": False, "stale": False}
BBCA = {
    "symbol": "BBCA", "name": "PT Bank Central Asia Tbk", "price": 5550,
    "change": -100, "change_pct": -1.77, "volume": 147_637_100, "market_time": NOW,
}
QUOTES = {
    "schema": "idx.quotes.v1", **OPTIONS,
    "data": [BBCA, {"symbol": "BBRI", "name": "PT Bank Rakyat Indonesia Tbk", "price": None}],
}
MARKET = {
    "schema": "idx.market.v1", **OPTIONS,
    "cached": True,
    "data": {
        "index": {"price": 8354.74, "change_pct": -0.63},
        "as_of": NOW, "market_open": False, "behind_session": False,
        "advancing": 220, "declining": 456, "unchanged": 235, "quoted": 911, "universe": 955,
        "gainers": [{"symbol": "ASII", "change_pct": 2.5}], "losers": [BBCA],
        "gainers_fallback": True, "losers_fallback": False,
        "most_active": [{**BBCA, "value": 819_385_905_000}],
    },
}
ASSETS = {

    "/dashboard.css": ("dashboard.css", "text/css; charset=utf-8"),
    "/dashboard.js": ("dashboard.js", "application/javascript; charset=utf-8"),
}


def smoke(browser, name, width, screenshots):
    mobile = width <= 620
    page = browser.new_page(
        viewport={"width": width, "height": 568 if width == 320 else 900}, locale="id-ID",
        has_touch=mobile, is_mobile=mobile, reduced_motion="reduce",
    )
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    market_requests = 0
    quote_requests = 0
    older_responses = []
    fundamentals_responses = []
    live_requests = []

    def serve(route):
        nonlocal market_requests, quote_requests
        url = route.request.url
        cors = {"Access-Control-Allow-Origin": SITE}
        if url == f"{API}/healthz":
            route.fulfill(json={"ok": True, "service": "idx-api"}, headers=cors)
        elif url == f"{API}/api/market":
            market_requests += 1
            route.fulfill(json=MARKET, headers=cors)
        elif url.startswith(f"{API}/api/quote?"):
            quote_requests += 1
            if quote_requests == 1:
                route.fulfill(status=503, json={"error": {"code": "unavailable"}}, headers=cors)
            else:
                route.fulfill(json=QUOTES, headers=cors)
        elif url.startswith(f"{API}/api/fundamentals/live?"):
            live_requests.append(url)
            symbol = parse_qs(urlsplit(url).query)["symbol"][0]
            route.fulfill(json={"schema": "idx.fundamentals.v1", **OPTIONS,
                "cached": True, "stale": False,
                "data": {"symbol": symbol, "currency": "IDR",
                         "valuation": {"market_cap": 1230000000000, "pe_trailing": 10, "price_to_book": 2},
                         "per_share": {"eps_ttm": 100}, "profitability": {"roe_pct": 15, "roa_pct": 2.5},
                         "dividend": {"yield_pct": 0}, "health": {"debt_to_equity": 0.6},
                         "sources": ["fixture:summary"]}}, headers=cors)
        elif url.startswith(f"{API}/api/fundamentals?"):
            symbol = parse_qs(urlsplit(url).query)["symbol"][0]
            snapshot = None
            if symbol == "BBRI":
                snapshot = {
                    "kind": "historical_pilot", "period": "annual",
                    "period_end": "2025-12-31", "market_as_of": "2025-12-30",
                    "verified_on": "2026-12-19",
                    "metrics": {
                        "eps_basic_idr_per_share": 398, "pe_fiscal_close_multiple": 9.20,
                        "price_to_book_multiple": None, "market_cap_idr": 554_710_000_000_000,
                    },
                    "sources": {"statements": "https://example.test/filing"},
                }
            payload = {"schema": "idx.fundamentals.snapshot.v1", "stale": False,
                       "data": {"symbol": symbol, "snapshot": snapshot}}
            if symbol == "BBRI" and not fundamentals_responses:
                fundamentals_responses.append((route, cors, payload))
            else:
                route.fulfill(headers=cors, json=payload)
        elif url.startswith(f"{API}/api/history?"):
            params = parse_qs(urlsplit(url).query)
            range_code = params["range"][0]
            symbol = params["symbol"][0]
            if symbol == "TLKM":
                route.fulfill(status=503, json={"error": {"code": "unavailable"}}, headers=cors)
                return
            if symbol == "BBCA":
                route.fulfill(headers=cors, json={"schema": "idx.daily-history.v1", **OPTIONS,
                    "data": {"symbol": symbol, "range": range_code, "currency": "IDR", "points": []}})
                return
            if range_code == "all":
                older = "before" in params
                days = ["2016-11-21", "2021-11-15"] if older else ["2021-11-22", "2026-11-16"]
                payload = {"symbol": symbol, "range": "all", "interval": "1wk", "currency": "IDR",
                           "calculation": {"method": "idx.technical.weekly.v1"},
                           "points": [{"date": day, "open": 3700, "high": 3800, "low": 3650,
                                       "close": 3750, "volume": 1200} for day in days]}
                if not older:
                    payload["next_before"] = "2021-11-21"
                response = {"schema": "idx.daily-history.v1", **OPTIONS, "data": payload}
                if older:
                    older_responses.append((route, cors, response))
                else:
                    route.fulfill(headers=cors, json=response)
                return
            if range_code == "3w" and "before" in params:
                assert params["before"] == ["2026-11-19"]
                assert params["indicators"] == ["true"]
                response = {"schema": "idx.daily-history.v1", **OPTIONS,
                    "data": {"symbol": symbol, "range": "3w", "currency": "IDR",
                             "calculation": {"method": "idx.technical.v2", "basis": "close"},
                             "points": [{"date": "2026-10-01", "close": 3500, "volume": 1000,
                                         "indicators": {"observations": 214, "sma20": 3500, "ema20": 3500}}]}}
                older_responses.append((route, cors, response))
                return
            ohl = {"open": 3700, "high": 3800, "low": 3650} if range_code == "3mo" else {}
            calculation = {"calculation": {"method": "idx.technical.v2", "basis": "close"}} if "indicators" in params else {}
            if range_code == "3w" and "indicators" in params:
                calculation["next_before"] = "2026-11-19"
            study = {"indicators": {"observations": 215, "sma20": 3610, "rsi14": 60,
                                   "macd": {"line": 5, "signal": 2, "histogram": 3}}}
            points = [
                {**ohl, **study, "date": "2026-11-19", "close": 3700, "volume": None, "adjusted_close": 3650},
                {**ohl, "date": "2026-11-20", "close": 3750, "volume": 1200, "provisional": not ohl},
            ]
            if range_code == "3mo":
                points.extend({**ohl, "date": str(date(2026, 11, 23) + timedelta(days=i)),
                               "close": 3751 + i, "volume": 2000 + i}
                              for i in (0, 1, 2, 3, 4, 7, 8))
            route.fulfill(headers=cors, json={
                "schema": "idx.daily-history.v1", **OPTIONS, "stale": "indicators" in params,
                "data": {**calculation, "symbol": "BBRI", "range": range_code, "currency": "IDR", "points": points},
            })
        elif url.startswith(f"{SITE}/issuer-catalog.json?"):
            route.fulfill(body=CATALOG, content_type="application/json")
        elif url.startswith(f"{SITE}/dashboard/") and url.endswith(".mjs"):
            module_name = url.removeprefix(f"{SITE}/dashboard/")
            route.fulfill(body=(PUBLIC / "dashboard" / module_name).read_text(encoding="utf-8"),
                          content_type="application/javascript; charset=utf-8")
        elif url.startswith(f"{SITE}/") and urlsplit(url).path in (
            "/", "/dashboard.html", "/stock.html", "/market.html"
        ):
            path = urlsplit(url).path.lstrip("/") or "index.html"
            route.fulfill(body=(PAGES / path).read_bytes(), content_type="text/html")
        elif url.startswith(f"{SITE}/") and url[len(SITE):] in ASSETS:
            path, content_type = ASSETS[url[len(SITE):]]
            body = (PUBLIC / path).read_text(encoding="utf-8")
            if path == "dashboard.css" and body.startswith("@import "):
                body = body.partition("\n")[2]
            route.fulfill(body=body, content_type=content_type)
        else:
            route.abort()

    page.route("**/*", serve)
    page.goto(f"{SITE}/#dashboard")
    expect(page.locator("html")).to_have_attribute("lang", "en")
    page.get_by_role("combobox", name="Language").select_option("id")
    expect(page.locator("#quoted")).to_have_text("911")
    expect(page.get_by_text("Pasar tutup")).to_be_visible()
    expect(page.locator("#gainers-list")).to_contain_text("ASII")
    expect(page.locator("#gainers-list")).to_contain_text("tanpa filter kapitalisasi pasar")
    expect(page.locator("#losers-list")).not_to_contain_text("tanpa filter kapitalisasi pasar")
    expect(page.get_by_text("Rp819.385.905.000")).to_be_visible()
    expect(page.get_by_role("status").filter(has_text="HTTP 503")).to_be_visible()
    page.get_by_role("button", name="Muat ulang watchlist").press("Enter")
    expect(page.locator("#detail-price")).to_have_text("Rp5.550")
    assert market_requests == 1 and quote_requests == 2

    ticker = page.get_by_role("textbox", name="Tambah ticker saham")
    ticker.fill("INVALID.US")
    ticker.press("Enter")
    expect(ticker).to_have_attribute("aria-invalid", "true")
    expect(ticker).to_be_focused()
    ticker.fill("")
    watchlist = page.get_by_role("region", name="Daftar pantau saham")
    search = watchlist.get_by_role("textbox", name="Cari di watchlist")
    search.fill("Tidak ada")
    expect(page.get_by_text("Tidak ada saham yang cocok dengan pencarian.")).to_be_visible()
    search.fill("")
    watchlist.get_by_role("combobox", name="Urutkan").select_option("volume")
    bbri = watchlist.get_by_role("button", name="BBRI PT Bank Rakyat Indonesia Tbk", exact=False)
    bbri.press("Enter")
    expect(bbri).to_have_attribute("aria-pressed", "true")
    expect(bbri).to_be_focused()
    expect(page.locator("#detail-price")).to_have_text("—")

    expect(page.locator("#refresh")).to_have_attribute("aria-disabled", "false")
    page.get_by_role("button", name="Perbarui data").press("Enter")
    expect(page.locator("#refresh")).to_have_attribute("aria-disabled", "false")
    assert market_requests == 2 and quote_requests == 3
    issuer_query = page.get_by_role("textbox", name="Cari di katalog emiten IDX")
    issuer_query.fill("Astra International")
    issuer_query.press("Enter")
    page.get_by_role("button", name="ASII · ASTRA INTERNATIONAL Tbk").press("Enter")
    expect(ticker).to_have_value("ASII")
    expect(ticker).to_be_focused()
    assert quote_requests == 3
    assert page.evaluate("document.documentElement.scrollWidth === innerWidth")
    assert page.locator(".dashboard-shell").evaluate("(el) => el.scrollWidth <= el.clientWidth")
    assert page.locator(".explorer-controls").evaluate("(el) => el.scrollWidth <= el.clientWidth")
    assert page.locator(".insights-grid").evaluate(
        "(el) => getComputedStyle(el).gridTemplateColumns.split(' ').length"
    ) == (2 if mobile else 4)
    assert page.locator(".movers-grid").evaluate(
        "(el) => getComputedStyle(el).gridTemplateColumns.split(' ').length"
    ) == (1 if mobile else 2 if width <= 900 else 3)
    assert page.locator("#refresh").evaluate("(el) => el.getBoundingClientRect().height") >= 44
    page.get_by_text("Grafik historis", exact=True).click()
    expect(page.get_by_text("Volume tertinggi · 1.200 saham")).to_be_visible()
    period = page.get_by_label("Rentang waktu")
    expect(period.locator("option")).to_have_count(6)
    period.select_option("3y")
    expect(page.get_by_text("Volume tertinggi · 1.200 saham")).to_be_visible()
    expect(page.locator("#history-rows tr")).to_have_count(0)
    page.get_by_text("Lihat data historis", exact=True).click()
    expect(page.get_by_role("table", name="Data historis").get_by_role("row")).to_have_count(3)
    observation = page.get_by_role("slider", name="Lihat observasi")
    expect(observation).to_have_attribute("aria-valuetext", "2026-11-20 · Penutupan Rp3.750 · Volume 1.200 · Sementara saat data diambil (*)")
    observation.press("Home")
    expect(observation).to_have_attribute("aria-valuetext", "2026-11-19 · Penutupan Rp3.700 · Volume —")
    assert page.locator(".dashboard-shell").evaluate("(el) => el.scrollWidth <= el.clientWidth")
    assert page.locator(".site-header").evaluate("(el) => el.scrollWidth <= el.clientWidth")
    language = page.get_by_role("combobox", name="Bahasa")
    expect(language.locator("option")).to_have_text(["ID", "EN"])
    language.select_option("en")
    expect(page.locator("html")).to_have_attribute("lang", "en")
    expect(page.get_by_text("Historical chart", exact=True)).to_be_visible()
    expect(page.locator("#gainers-list")).to_contain_text("without a market-cap filter")
    expect(page.get_by_text("Highest volume · 1,200 shares")).to_be_visible()
    expect(page.get_by_role("table", name="Historical records")).to_be_visible()
    assert quote_requests == 3
    expect(page.get_by_role("slider", name="Inspect an observation")).to_have_attribute(
        "aria-valuetext", "2026-11-19 · Close Rp3,700 · Volume —"
    )
    page.locator(".dashboard-shell").screenshot(path=screenshots / f"dashboard-{name}.png")
    page.reload()
    expect(page.get_by_role("combobox", name="Language")).to_have_value("en")
    page.get_by_role("combobox", name="Language").select_option("id")
    expect(page.get_by_text("Grafik historis", exact=True)).to_be_visible()
    page.goto(SITE)
    expect(page.locator('nav [aria-current="page"]')).to_have_text("Beranda")
    assert page.locator("#refresh").count() == 0
    counts = (market_requests, quote_requests)
    page.get_by_role("link", name="Pasar", exact=True).click()
    expect(page.locator("#quoted")).to_have_text("911")
    assert (market_requests, quote_requests) == (counts[0] + 1, counts[1])
    page.goto(SITE + "/stock.html?symbol=bbri.jk&range=3y")
    expect(page.locator("#detail-title")).to_contain_text("BBRI")
    expect(page.locator('#history-range [data-range="3y"]')).to_have_attribute("aria-pressed", "true")
    if width <= 900:
        page.locator("#watchlist-view-all").click()
    expect(page.locator("#live-fundamentals")).to_be_visible()
    expect(page.locator("#live-fundamentals-data")).to_be_visible()
    assert live_requests[-1].endswith("/api/fundamentals/live?symbol=BBRI")
    assert (market_requests, quote_requests) == (counts[0] + 1, counts[1] + 1)
    expect(page.locator("section#history-panel")).to_be_visible()
    expect(page.locator("#chart-symbol")).to_have_text("BBRI")
    assert page.locator("#stocks").evaluate("(el) => el.scrollWidth <= el.clientWidth")
    assert page.locator("#stocks .stock").evaluate_all("""(cards) => cards.length > 0 && cards.every(card => {
        const rect = card.getBoundingClientRect();
        const quote = card.querySelector('.stock-right').getBoundingClientRect();
        const list = card.parentElement.getBoundingClientRect();
        return rect.right <= list.right + 1 && quote.right <= rect.right + 1 && card.scrollWidth <= card.clientWidth;
    })""")

    expect(page.locator("#financial-chart canvas").first).to_be_visible()
    expect(page.locator("#fundamentals-status")).to_contain_text("Memuat fundamental")
    route, cors, response = fundamentals_responses[0]
    route.fulfill(headers=cors, json=response)
    expect(page.locator("#fundamentals-eps")).to_have_text("Rp398")
    expect(page.locator("#fundamentals-pb")).to_have_text("—")
    expect(page.locator("#fundamentals-period")).to_contain_text("31 Des 2025")
    expect(page.locator("#fundamentals-sources a")).to_have_attribute("href", "https://example.test/filing")
    assert page.locator("#fundamentals").evaluate("(el) => el.scrollWidth <= el.clientWidth")
    page.get_by_role("combobox", name="Bahasa").select_option("en")
    expect(page.locator("#fundamentals-heading")).to_have_text("Historical fundamentals")
    expect(page.locator("#fundamentals-cap")).to_have_text("Rp554.71 tn")
    page.get_by_role("combobox", name="Language").select_option("id")
    expect(page.locator("#history-rows tr")).to_have_count(0)
    assert page.locator("#issuer-search").bounding_box()["y"] < page.locator("#history-panel").bounding_box()["y"]
    if width <= 900:
        assert page.locator(".dashboard-list").bounding_box()["y"] < page.locator(".quote-summary").bounding_box()["y"]
    else:
        assert page.locator(".dashboard-list").bounding_box()["x"] > page.locator("#history-panel").bounding_box()["x"]
    expect(page.locator("#history-loading")).to_be_hidden()
    page.locator('#history-range [data-range="3w"]').click()
    assert "symbol=BBRI&range=3w" in page.url
    page.go_back()
    expect(page.locator('#history-range [data-range="3y"]')).to_have_attribute("aria-pressed", "true")
    expect(page.locator("#history-style")).to_have_value("line")
    expect(page.locator("#history-style")).to_be_disabled()
    expect(page.locator("#financial-chart canvas").first).to_be_visible()
    page.locator('#history-range [data-range="3mo"]').click()
    expect(page.locator("#history-style")).to_have_value("candlestick")
    expect(page.locator("#history-style")).to_be_enabled()
    canvas = page.locator("#financial-chart canvas").first
    expect(canvas).to_be_visible()
    if mobile:
        page.locator("#financial-chart").tap()
    page.locator("#financial-chart").hover()
    page.mouse.wheel(0, -120)
    page.locator("#history-style").select_option("line")
    expect(page.locator("#history-data")).to_have_class("interactive")
    expect(page.locator("#history-observation")).to_contain_text("Tertinggi")
    controls = page.locator("#indicator-controls")
    expect(controls.get_by_label("SMA20", exact=True)).to_be_checked()
    assert controls.evaluate("(el) => el.scrollWidth <= el.clientWidth")
    assert controls.locator("label").evaluate_all("(els) => els.every(el => el.getBoundingClientRect().height >= 44)")
    expect(page.locator("#history-first-date")).to_have_text("2026-11-19")
    expect(page.locator("#history-last-date")).to_have_text("2026-12-01")
    if not page.locator("#manual-observation").evaluate("(el) => el.open"):
        page.locator("#manual-observation summary").click()
    assert page.locator(".history-slider-dates").evaluate("""el => {
        const rect = el.getBoundingClientRect();
        return el.firstElementChild.getBoundingClientRect().left === rect.left
            && el.lastElementChild.getBoundingClientRect().right === rect.right;
    }""")
    if not page.locator("#manual-observation").evaluate("(el) => el.open"):
        page.locator("#manual-observation summary").click()
    page.locator("#history-point").press("Home")
    for key, value in {"close": "Rp3.700", "open": "Rp3.700", "high": "Rp3.800",
                       "low": "Rp3.650", "volume": "—"}.items():
        expect(page.locator(f"#history-observation-{key}")).to_have_text(value)
    expect(page.locator("#indicator-readout")).to_contain_text("SMA20 3.610")
    page.locator("#history-records-summary").press("Enter")
    count = page.locator("#history-record-count")
    expect(count).to_have_text("7 data ditampilkan")
    rows = page.locator("#history-rows tr")
    expect(rows).to_have_count(7)
    expect(rows.first.get_by_role("img", name="Naik dari penutupan sebelumnya")).to_be_visible()
    page.locator("#history-sort-close").press("Enter")
    expect(page.locator("#history-sort-close-heading")).to_have_attribute("aria-sort", "descending")
    page.locator("#history-sort-close").press("Enter")
    expect(rows.first.locator("td").first).to_have_text("2026-11-19")
    expect(rows.first.locator(".history-movement")).to_have_count(0)
    expect(rows.nth(1).get_by_role("img", name="Naik dari penutupan sebelumnya")).to_be_visible()
    page.locator("#history-sort-adjusted_close").press("Enter")
    expect(rows.first.locator("td").first).to_have_text("2026-11-19")
    page.locator("#history-sort-volume").press("Enter")
    expect(rows.first.locator("td").first).to_have_text("2026-12-01")
    page.locator("#history-sort-volume").press("Enter")
    expect(rows.first.locator("td").first).to_have_text("2026-11-20")
    page.locator("#history-sort-volume").press("Enter")
    expect(page.locator("#history-date-heading")).to_have_attribute("aria-sort", "descending")
    more = page.locator("#history-records-more")
    expect(more).to_be_visible()
    assert page.evaluate("document.documentElement.scrollWidth === innerWidth")
    assert page.locator("#history-panel").evaluate("(el) => el.scrollWidth <= el.clientWidth")
    assert page.locator(".history-meta .history-card, .history-observation-values dd").evaluate_all(
        "(els) => els.every(el => el.scrollWidth <= el.clientWidth)"
    )
    page.locator(".dashboard-shell").screenshot(path=screenshots / f"stock-explorer-{name}.png")
    page.get_by_role("combobox", name="Bahasa").select_option("en")
    expect(count).to_have_text("7 records shown")
    expect(more).to_have_text("☷Show more historical records")
    expect(page.locator("#history-observation-close")).to_have_text("Rp3,700")
    more.press("Enter")
    expect(rows).to_have_count(9)
    expect(more).to_be_hidden()
    page.get_by_role("combobox", name="Language").select_option("id")
    baseline = page.locator("#financial-chart canvas").count()
    controls.get_by_label("RSI14").check()
    controls.get_by_label("MACD").check()
    assert page.locator("#financial-chart canvas").count() > baseline
    if not page.locator("#manual-observation").evaluate("(el) => el.open"):
        page.locator("#manual-observation summary").click()
    page.locator("#history-point").press("Home")
    expect(page.locator("#indicator-readout")).to_contain_text("RSI14 60")
    controls.get_by_label("RSI14").uncheck()
    controls.get_by_label("MACD").uncheck()
    expect(page.locator("#financial-chart canvas")).to_have_count(baseline)
    expect(page.locator("#history-status")).to_contain_text("Data lama")
    page.locator('#history-range [data-range="3w"]').click()
    expect(page.locator("#history-older")).to_have_count(0)
    expect(page.locator("#history-dates")).to_contain_text("2026-11-19")
    canvas = page.locator("#financial-chart canvas").first
    expect(canvas).to_be_visible()
    original_canvas = canvas.element_handle()
    page.locator('#history-range [data-range="3w"]').click()
    assert original_canvas.evaluate("(el) => el.isConnected")
    original_chart = page.locator("#financial-chart").bounding_box()
    loading = page.locator("#history-page-loading")
    expect(loading).to_be_hidden()
    if not mobile:
        page.locator("#financial-chart").hover()
        page.mouse.wheel(0, 240)
        page.wait_for_timeout(250)
        assert not older_responses, "Page scroll over chart must not load earlier history"
    if mobile:
        page.locator("#financial-chart").press("ArrowLeft")
    else:
        canvas = page.locator("#financial-chart canvas").first
        expect(canvas).to_be_visible()
        canvas.scroll_into_view_if_needed()
        rect = canvas.bounding_box()
        page.mouse.move(rect["x"] + rect["width"] * 0.25, rect["y"] + rect["height"] * 0.5)
        page.mouse.down()
        page.mouse.move(rect["x"] + rect["width"] * 0.75, rect["y"] + rect["height"] * 0.5, steps=12)
        page.mouse.up()
    expect(loading).to_be_visible()
    assert original_canvas.evaluate("(el) => el.isConnected")
    route, cors, response = older_responses.pop(0)
    route.fulfill(status=503, headers=cors, json={"error": "temporary failure"})
    expect(page.locator("#history-page-error")).to_be_visible()
    expect(loading).to_be_hidden()
    assert original_canvas.evaluate("(el) => el.isConnected")
    expect(page.locator("#history-records-error")).to_be_visible()
    more.press("Enter")
    expect(loading).to_be_visible()
    expect(more).to_have_attribute("aria-disabled", "true")
    route, cors, response = older_responses.pop(0)
    route.fulfill(headers=cors, json=response)
    expect(page.locator("#history-page-error")).to_be_hidden()
    expect(page.locator("#history-records-error")).to_be_hidden()
    expect(page.locator("#history-dates")).to_contain_text("2026-10-01")
    expect(loading).to_be_hidden()
    assert original_canvas.evaluate("(el) => el.isConnected")
    assert page.locator("#financial-chart").bounding_box()["height"] == original_chart["height"]
    expect(page.locator("#history-older")).to_have_count(0)
    expect(page.locator('#history-range [data-range="3w"]')).to_have_attribute("aria-pressed", "true")
    assert "range=3w" in page.url
    if not page.locator("#manual-observation").evaluate("(el) => el.open"):
        page.locator("#manual-observation summary").click()
    page.locator("#history-point").press("Home")
    expect(page.locator("#indicator-readout")).to_contain_text("SMA20 3.500")
    page.locator('#history-range [data-range="all"]').click()
    expect(page.locator("#weekly-notice")).to_be_visible()
    page.locator("#history-style").select_option("candlestick")
    expect(page.locator("#history-style")).to_have_value("candlestick")
    expect(page.locator("#history-older")).to_have_count(0)
    canvas = page.locator("#financial-chart canvas").first
    expect(canvas).to_be_visible()
    original_canvas = canvas.element_handle()
    page.locator("#financial-chart").press("ArrowLeft")
    expect(loading).to_be_visible()
    assert original_canvas.evaluate("(el) => el.isConnected")
    route, cors, response = older_responses.pop(0)
    route.fulfill(headers=cors, json=response)
    expect(page.locator("#history-dates")).to_contain_text("2016-11-21")
    expect(count).to_have_text("4 data ditampilkan")
    expect(more).to_be_hidden()
    expect(loading).to_be_hidden()
    assert original_canvas.evaluate("(el) => el.isConnected")
    assert not older_responses
    expect(page.locator("#history-older")).to_have_count(0)
    page.locator('#history-range [data-range="3mo"]').click()
    page.locator("#symbol").fill("BBCA")
    page.locator("#add").click()
    expect(page.locator("#history-status")).to_contain_text("Belum ada data historis BBCA")
    expect(page.locator("#fundamentals-status")).to_contain_text("Belum ada snapshot fundamental")
    expect(page.locator("#fundamentals-data")).to_be_hidden()
    expect(page.locator("#financial-chart")).to_be_hidden()
    page.locator("#symbol").fill("TLKM")
    page.locator("#add").click()
    expect(page.locator("#history-retry")).to_be_visible()
    expect(page.locator("#history-status")).to_contain_text("Histori TLKM belum dapat dimuat")
    assert live_requests, "Public build must load live fundamentals automatically"
    page.locator("#issuer-query").fill("ASII")
    page.locator("#issuer-search button").click()
    page.locator("#issuer-results button").first.click()
    expect(page.locator("#detail-title")).to_have_text("ASII")
    expect(page.locator('#stocks [data-ticker="ASII"]')).to_have_count(0)
    expect(page.locator("#watchlist-toggle")).to_have_attribute("aria-pressed", "false")
    # Wait for the selected issuer's existing quote batch before toggling.
    expect(page.locator("#refresh")).to_have_attribute("aria-disabled", "false")
    count_before = quote_requests
    page.locator("#watchlist-toggle").click()
    expect(page.locator('#stocks [data-ticker="ASII"]')).to_have_count(1)
    page.locator("#watchlist-toggle").click()
    expect(page.locator('#stocks [data-ticker="ASII"]')).to_have_count(0)
    expect(page.locator("#detail-title")).to_have_text("ASII")
    assert quote_requests == count_before
    expect(page.locator("#live-fundamentals")).to_be_visible()
    assert not errors, errors
    page.close()
    print(f"{name}: layout, keyboard interaction and recovery passed", flush=True)



def preview_smoke(browser, width, screenshots, preview):
    """Synthetic data only; never sends a request to a real provider."""
    site = "http://127.0.0.1:8765"
    page = browser.new_page(viewport={"width": width, "height": 900},
                            has_touch=width < 620, is_mobile=width < 620)
    live_requests = []
    health_requests = []
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))

    def serve(route):
        parts = urlsplit(route.request.url)
        if parts.netloc != "127.0.0.1:8765":
            route.abort()
            return
        path = parts.path
        symbol = parse_qs(parts.query).get("symbol", ["BBCA"])[0]
        if path == "/healthz":
            health_requests.append(path)
            if len(health_requests) == 1:
                route.fulfill(status=503, headers={"Retry-After": "2"})
            else:
                route.fulfill(json={"ok": True, "service": "idx-api"})
        elif path == "/api/fundamentals/live":
            assert len(health_requests) == 2
            live_requests.append(symbol)
            route.fulfill(json={"schema": "idx.fundamentals.v1", **OPTIONS,
                "cached": True, "stale": True,
                "data": {"symbol": symbol, "currency": "IDR",
                         "valuation": {"market_cap": 1230000000000, "pe_trailing": 10, "price_to_book": 2},
                         "per_share": {"eps_ttm": 100 if symbol != "PWON" else None},
                         "profitability": {"roe_pct": 15, "roa_pct": 2.5},
                         "dividend": {"yield_pct": 0}, "health": {"debt_to_equity": 0.6},
                         "sources": ["fixture:summary"]}})
        elif path == "/api/quote":
            route.fulfill(json=QUOTES)
        elif path == "/api/fundamentals":
            route.fulfill(json={"schema": "idx.fundamentals.snapshot.v1", **OPTIONS,
                "data": {"symbol": symbol, "snapshot": {"kind": "historical_pilot", "period": "annual",
                    "period_end": "2025-12-31", "market_as_of": None, "verified_on": "2026-12-19",
                    "metrics": {"eps_basic_idr_per_share": 100}, "sources": {}} if symbol == "BBCA" else None}})
        elif path == "/api/history":
            route.fulfill(json={"schema": "idx.daily-history.v1", **OPTIONS,
                "data": {"symbol": symbol, "range": parse_qs(parts.query)["range"][0],
                         "points": [], "currency": "IDR"}})
        elif path == "/issuer-catalog.json":
            route.fulfill(body=CATALOG, content_type="application/json")
        elif path == "/stock.html":
            route.fulfill(body=(preview / "stock.html").read_bytes(), content_type="text/html")
        elif path in ASSETS:
            filename, mime = ASSETS[path]
            route.fulfill(body=(PUBLIC / filename).read_bytes(), content_type=mime)
        elif path.startswith("/dashboard/") and path.endswith(".mjs"):
            route.fulfill(body=(PUBLIC / path.lstrip("/")).read_bytes(), content_type="application/javascript")
        else:
            route.abort()

    page.route("**/*", serve)
    page.goto(site + "/stock.html?symbol=BBCA")
    expect(page.locator("#backend-startup-title")).to_have_text("Starting data service…")
    page.locator("#dashboard-language").select_option("id")
    expect(page.locator("#backend-startup-title")).to_have_text("Menyiapkan layanan data…")
    expect(page.locator("#backend-startup-title")).to_be_empty()
    page.locator("#dashboard-language").select_option("en")
    panel = page.locator("#live-fundamentals")
    button = page.locator("#live-fundamentals-load")
    expect(panel).to_be_visible()
    expect(page.locator("#fundamentals-data")).to_be_visible()
    expect(button).to_have_text("Refresh report")
    assert live_requests == ["BBCA"]
    assert len(health_requests) == 2
    expect(page.locator("#live-fundamentals-cap")).to_have_text("1.23 tn IDR")
    expect(page.locator("#live-fundamentals-yield")).to_have_text("0%")
    expect(page.locator("#live-fundamentals-period")).to_contain_text("Not reported")
    expect(page.locator("#live-fundamentals-status")).to_contain_text("stale")
    assert panel.evaluate("(el) => el.scrollWidth <= el.clientWidth")
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
    page.locator("#live-fundamentals").screenshot(path=screenshots / f"private-fundamentals-fixture-{width}.png")
    page.locator("#dashboard-language").select_option("id")
    expect(page.locator("#live-fundamentals-heading")).to_have_text("Fundamental dari penyedia data")
    expect(page.locator("#live-fundamentals-cap")).to_have_text("1,23 T IDR")
    if width <= 900:
        page.locator("#watchlist-view-all").click()
    page.locator("#symbol").fill("BBRI")
    page.locator("#add").click()
    expect(page.locator("#live-fundamentals-data")).to_be_visible()
    assert live_requests == ["BBCA", "BBRI"]
    page.locator("#symbol").fill("PWON")
    page.locator("#add").click()
    expect(page.locator("#live-fundamentals-data")).to_be_visible()
    expect(page.locator("#live-fundamentals-eps")).to_have_text("N/A")
    expect(page.locator("#live-fundamentals-status")).to_contain_text("Sebagian metrik tidak tersedia")
    assert live_requests == ["BBCA", "BBRI", "PWON"]
    assert not errors, errors
    page.close()
    print(f"local preview {width}px: automatic data, localization and selection passed", flush=True)

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--chrome", help="Chrome executable (defaults to Playwright Chromium)")
    parser.add_argument("--screenshots", type=Path, required=True)
    args = parser.parse_args()
    args.screenshots.mkdir(parents=True, exist_ok=True)
    generated = tempfile.TemporaryDirectory()
    PAGES = Path(generated.name)
    subprocess.run([sys.executable, PUBLIC.parent / "scripts/dashboard-pages.py", PAGES], check=True)
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(executable_path=args.chrome)
        smoke(browser, "mobile-compact", 320, args.screenshots)
        smoke(browser, "mobile", 390, args.screenshots)
        smoke(browser, "tablet", 768, args.screenshots)
        smoke(browser, "desktop-narrow", 980, args.screenshots)
        smoke(browser, "desktop", 1440, args.screenshots)
        with tempfile.TemporaryDirectory() as preview:
            subprocess.run([sys.executable, PUBLIC.parent / "scripts/dashboard-pages.py", preview,
                            "--loopback-api"], check=True)
            preview_smoke(browser, 390, args.screenshots, Path(preview))
            preview_smoke(browser, 1440, args.screenshots, Path(preview))
        browser.close()
