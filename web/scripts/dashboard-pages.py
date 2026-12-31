"""Emit standalone Pages documents from the shared dashboard shell and panel markup."""
from pathlib import Path
import argparse

PUBLIC = Path(__file__).resolve().parents[1] / "public"
ROUTES = {
    "landing": ("index.html", "Beranda", "Home"),
    "market": ("market.html", "Ringkasan pasar", "Market Overview"),
    "stock": ("stock.html", "Eksplorasi saham", "Stock Explorer"),
    "dashboard": ("dashboard.html", "", ""),
}


STOCK_RANGE_SELECTOR = """<div id="history-range" class="range-selector" role="group" aria-label="Rentang waktu" data-en-aria-label="Date range">
                  <button type="button" data-range="3w" aria-pressed="false" aria-label="3 minggu" data-en-aria-label="3 weeks">3W</button>
                  <button type="button" data-range="1mo" aria-pressed="true" aria-label="1 bulan" data-en-aria-label="1 month">1M</button>
                  <button type="button" data-range="3mo" aria-pressed="false" aria-label="3 bulan" data-en-aria-label="3 months">3M</button>
                  <button type="button" data-range="ytd" aria-pressed="false" aria-label="Sejak awal tahun" data-en-aria-label="Year to date">YTD</button>
                  <button type="button" data-range="1y" aria-pressed="false" aria-label="1 tahun" data-en-aria-label="1 year">1Y</button>
                  <button type="button" data-range="3y" aria-pressed="false" aria-label="3 tahun" data-en-aria-label="3 years">3Y</button>
                  <button type="button" data-range="all" aria-pressed="false" aria-label="Semua (mingguan)" data-en-aria-label="All (weekly)">ALL</button>
                </div>"""


def pages(destination, loopback_api=False):
    destination.mkdir(parents=True, exist_ok=True)
    source = (PUBLIC / "dashboard.html").read_text(encoding="utf-8")
    for page, (file, title, english) in ROUTES.items():
        active = [True]
        lines = []
        for line in source.splitlines(keepends=True):
            if line.startswith("<!-- pages "):
                active.append(active[-1] and page in line.split()[2:-1])
            elif line.startswith("<!-- live fundamentals start -->"):
                active.append(active[-1])
            elif line.startswith("<!-- live fundamentals end -->"):
                active.pop()
            elif line.startswith("<!-- end pages -->"):
                active.pop()
            elif active[-1]:
                lines.append(line)
        assert active == [True]
        html = "".join(lines).replace('data-page="dashboard"', f'data-page="{page}"')
        html = html.replace(f'data-route="{page}"', f'data-route="{page}" aria-current="page"')
        if page == "landing":
            html = html.replace('href="#dashboard"', 'href="./market.html"')
        if page in ("market", "stock"):
            html = html.replace('<h2 data-en="Explore the market.">Jelajahi pasar.</h2>',
                                f'<h1 data-en="{english}">{title}</h1>')
            html = html.replace("Indonesian Market Data</title>", english + "</title>").replace(
                'Indonesian Market Data">Thomas IDX Lab — Data Saham Indonesia',
                f'{english}">Thomas IDX Lab — {title}')
        if page == "stock":
            def extract(start, end):
                nonlocal html
                before, rest = html.split(start, 1)
                content, after = rest.split(end, 1)
                html = before + after
                return content.strip()

            chart = extract("<!-- history start -->", "<!-- history end -->")
            chart = chart.removeprefix('<details id="history-panel" class="history-panel">').removesuffix("</details>")
            chart = chart.replace('<summary data-en="Historical chart">Grafik historis</summary>',
                                  '<h2 id="chart-heading"><span id="chart-symbol"></span> · <span data-en="Historical chart">Grafik historis</span></h2>')
            chart = chart.replace('aria-describedby="history-observation-text"', 'aria-describedby="history-observation"')
            # Use the same source controls/chart frame for the legacy and stock pages.
            before_range, rest = chart.split("<!-- range start -->", 1)
            _, after_range = rest.split("<!-- range end -->", 1)
            chart = before_range + after_range
            before_status, rest = chart.split("<!-- chart status start -->", 1)
            status, after_status = rest.split("<!-- chart status end -->", 1)
            chart = before_status + after_status
            before_area, rest = chart.split("<!-- chart area start -->", 1)
            area, after_area = rest.split("<!-- chart area end -->", 1)
            area = '<div class="chart-toolbar"><span id="history-interval"></span>' + area
            area = area.replace('<p id="history-chart-status"', '</div><p id="history-chart-status"', 1)
            chart = before_area.replace('<div id="history-data" hidden>',
                '<div id="history-chart-area" hidden>' + area + '</div>' + STOCK_RANGE_SELECTOR + status +
                '<div id="history-data" hidden>', 1) + after_area
            # The chart-driven readout is always visible; the slider is a secondary disclosure.
            before, rest = chart.split("<!-- observation start -->", 1)
            observation, after = rest.split("<!-- observation end -->", 1)
            chart = before + after
            chart = chart.replace('<fieldset id="indicator-controls">', observation + '\n<fieldset id="indicator-controls">', 1)
            panel = '<section id="history-panel" class="history-panel" aria-labelledby="chart-heading">' + chart + '</section>'

            toolbar = extract("<!-- toolbar start -->", "<!-- toolbar end -->")
            toolbar = toolbar.replace('<span id="mode" class="mode" data-en="Loading market data…">Memuat data pasar…</span>', '')
            feedback = extract("<!-- quote feedback start -->", "<!-- quote feedback end -->")
            quote = extract("<!-- quote start -->", "<!-- quote end -->")
            quote = quote.replace('class="detail"', 'class="quote-summary"')
            quote = quote.replace('<div class="section-head">', '<div class="quote-identity"><div class="section-head">', 1)
            quote = quote.replace('<p id="detail-name" class="company-name"></p>', '<p id="detail-name" class="company-name"></p></div>', 1)
            quote += '<div class="quote-actions"><button id="watchlist-toggle" class="action-button" type="button" aria-pressed="false"></button>' + toolbar + '</div>'
            quote += '<p id="watchlist-feedback" class="notice" role="status"></p>' + feedback + '</section>'

            search = extract('<form id="issuer-search"', '</form>')
            search = '<form id="issuer-search" ' + search + '</form>'
            search = search.replace('The catalog uses the repository’s issuer snapshot. Quotes load after a ticker is added.', 'Catalog: repository issuer snapshot.').replace('Katalog mengikuti snapshot emiten di repositori. Harga dimuat setelah ticker ditambahkan.', 'Katalog: snapshot emiten repositori.')
            html = html.replace('<div class="dashboard-body">',
                                '<div class="stock-search">' + search + '</div>\n<div id="watchlist-mobile-slot"></div>\n' + quote +
                                '<div class="dashboard-body">' + panel)
            html = html.replace('<section class="dashboard-list" aria-labelledby="watchlist-heading">', '<section id="watchlist-panel" class="dashboard-list" aria-labelledby="watchlist-heading">')
            quick_switch = '''
              <div class="watchlist-quick-nav">
                <div class="watchlist-quick-heading">
                  <h3 id="watchlist-quick-heading">Watchlist</h3>
                  <button id="watchlist-view-all" type="button" aria-expanded="false" aria-controls="watchlist-disclosure">
                    <span id="watchlist-view-all-label">Lihat semua</span><span class="watchlist-chevron" aria-hidden="true"></span>
                  </button>
                </div>
                <div id="watchlist-quick-switch" role="group" aria-label="Pilih saham dari watchlist" data-en-aria-label="Switch watched stock"></div>
                <p id="watchlist-quick-empty" class="notice" hidden data-en="Your watchlist is empty.">Watchlist kosong.</p>
              </div>'''
            html = html.replace('<div class="section-head"><h3 id="watchlist-heading" data-en="Stock watchlist">Daftar pantau saham</h3></div>',
                                quick_switch + '<details id="watchlist-disclosure" open><summary id="watchlist-heading" data-en="Stock watchlist">Daftar pantau saham</summary>')
            html = html.replace('<p id="empty" class="empty-state" role="status"></p>\n            </section>',
                                '<p id="empty" class="empty-state" role="status"></p></details></section>')
            historical = extract("<!-- historical fundamentals start -->", "<!-- historical fundamentals end -->")
            # The generator consumes the live-section markers when building all public pages.
            html = html.replace('<section id="live-fundamentals"', '<section class="fundamental-stack"><section id="live-fundamentals"', 1)
            html = html.replace('<p class="footnote"', historical + '\n<p class="footnote"', 1)
        if loopback_api:
            html = html.replace('name="idx-api-base" content="https://idx-api-1bd1.onrender.com"',
                                'name="idx-api-base" content=""')
            html = html.replace("connect-src 'self' https://idx-api-1bd1.onrender.com", "connect-src 'self'")
        (destination / file).write_text(html, encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--loopback-api", action="store_true",
                        help="Use same-origin API endpoints for local previews")
    args = parser.parse_args()
    pages(args.destination, args.loopback_api)
