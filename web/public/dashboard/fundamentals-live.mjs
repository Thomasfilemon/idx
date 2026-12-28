import { createPanelState, loadPanel } from "./api.mjs";
import { calendarDay } from "./history-data.mjs";
import { normalizeSymbol, validSymbol } from "./watchlist.mjs";

const SCHEMA = "idx.fundamentals.v1";
const NA = "N/A";

export function createLiveFundamentalsPanel({ document, api, formatting, tr, selectedSymbol }) {
  const $ = name => document.getElementById("live-fundamentals" + (name ? "-" + name : ""));
  const panel = createPanelState();
  let symbol;
  const unknown = () => tr("Tidak dilaporkan", "Not reported");
  const currency = value => typeof value === "string" && /^[A-Z]{3}$/.test(value) ? value : null;
  const quantity = (n, suffix = "") => Number.isFinite(n) ? formatting.number(n) + suffix : NA;

  function render() {
    const meta = panel.meta;
    const error = panel.error;
    const disabled = error?.code === "fundamentals_disabled"
      || (error?.status === 404 && !error.code);
    const data = disabled ? null : meta?.data;
    const eligible = validSymbol(symbol) && !["fundamentals_unsupported", "invalid_fundamentals_query"].includes(error?.code);
    $("").hidden = false;
    $("").setAttribute("aria-busy", String(panel.loading));
    $("load").disabled = !eligible || disabled || panel.loading;
    $("load").textContent = panel.loading ? tr("Memuat…", "Loading…")
      : error && !disabled ? tr("Coba lagi", "Retry")
      : data ? tr("Perbarui laporan", "Refresh report") : tr("Muat laporan penyedia", "Load provider report");
    $("data").hidden = !data;
    const messages = [];
    if (!eligible) messages.push(tr("Pilih saham yang tercatat di BEI.", "Select an IDX-listed equity."));
    else if (panel.loading) messages.push(tr("Memuat laporan penyedia…", "Loading provider report…"));
    else if (disabled) messages.push(tr("Laporan fundamental live belum diaktifkan.", "Live fundamentals are currently disabled."));
    else if (error) {
      if (error.code === "fundamentals_busy" || error.status === 429) {
        messages.push(tr("Layanan sedang sibuk. Coba lagi nanti.", "The service is busy. Try again later."));
      } else if (error.status === 504 || error.name === "AbortError") {
        messages.push(tr("Waktu tunggu laporan habis. Coba lagi nanti.", "The report timed out. Try again later."));
      } else if (["fundamentals_unavailable", "not_found"].includes(error.code)) {
        messages.push(tr("Penyedia belum memiliki laporan yang dapat ditampilkan.", "The provider has no usable report right now."));
      } else if (error.status === 503) {
        messages.push(tr("Penyedia data sementara tidak tersedia. Coba lagi nanti.", "The data provider is temporarily unavailable. Try again later."));
      } else {
        messages.push(data ? tr("Pembaruan gagal.", "Refresh failed.") : tr("Laporan penyedia tidak dapat dimuat.", "Provider report could not be loaded."));
      }
      if (data) messages.push(tr("Menampilkan laporan sebelumnya.", "Showing the previous report."));
    }
    if (data && !panel.loading) {
      if (meta.stale) messages.push(tr("Data tersimpan mungkin usang.", "Cached data may be stale."));
      else if (meta.cached) messages.push(tr("Data dari cache.", "Served from cache."));
      if (meta.warnings?.length) messages.push(tr("Penyedia melaporkan keterbatasan data.", "The provider reported data limitations."));
    }
    if (!data) {
      $("status").textContent = messages.join(" ");
      return;
    }

    const trading = currency(data.currency);
    const statements = currency(data.financial_currency);
    const mixed = trading && statements && trading !== statements;
    const cap = data.valuation?.market_cap;
    $("cap").textContent = Number.isFinite(cap)
      ? quantity(cap >= 1e12 ? cap / 1e12 : cap,
        (cap >= 1e12 ? tr(" T", " tn") : "") + (trading ? " " + trading : "")) : NA;
    $("eps").textContent = quantity(data.per_share?.eps_ttm);
    $("pe").textContent = quantity(data.valuation?.pe_trailing, "×");
    $("pb").textContent = mixed ? NA : quantity(data.valuation?.price_to_book, "×");
    $("roe").textContent = quantity(data.profitability?.roe_pct, "%");
    $("roa").textContent = quantity(data.profitability?.roa_pct, "%");
    $("yield").textContent = quantity(data.dividend?.yield_pct, "%");
    $("de").textContent = quantity(data.health?.debt_to_equity, "×");
    if (!panel.loading && !error
      && ["cap", "eps", "pe", "pb", "roe", "roa", "yield", "de"].some(key => $(key).textContent === NA)) {
      messages.push(tr("Sebagian metrik tidak tersedia.", "Some metrics are unavailable."));
    }
    $("status").textContent = messages.join(" ");
    $("currencies").textContent = tr("Mata uang perdagangan", "Trading currency") + ": " + (trading || unknown())
      + " · " + tr("Mata uang laporan keuangan", "Financial statement currency") + ": " + (statements || unknown());
    const period = value => calendarDay(value) !== null ? value : unknown();
    $("period").textContent = tr("Akhir tahun buku", "Fiscal year-end") + ": " + period(data.fiscal_year_end)
      + " · " + tr("Kuartal terakhir", "Most recent quarter") + ": " + period(data.most_recent_quarter);
    $("comparability").textContent = mixed
      ? tr("P/B disembunyikan karena mata uang berbeda. EPS dan P/E tidak dapat dibandingkan lintas mata uang tanpa verifikasi.",
        "P/B omitted due to mismatched currencies. EPS and P/E are not comparable across currencies without verification.")
      : !trading || !statements
        ? tr("Mata uang belum terverifikasi; EPS, P/E dan P/B ditampilkan sesuai laporan penyedia, bukan rasio yang telah divalidasi.",
          "Currency is unverified; EPS, P/E and P/B are shown as provider-reported, not validated comparable ratios.")
        : "";
    const sources = Array.isArray(data.sources) ? data.sources.filter(s => typeof s === "string") : [];
    $("source").textContent = tr("Penyedia", "Provider") + ": " + (meta.provider || unknown())
      + " · " + tr("Sumber", "Sources") + ": " + (sources.join(", ") || unknown());
    $("fetched").textContent = tr("Diambil", "Fetched") + ": " + formatting.date(meta.fetched_at);
  }

  function update(force = false) {
    const next = normalizeSymbol(selectedSymbol());
    if (!force && next === symbol) return;
    panel.controller?.abort();
    Object.assign(panel, createPanelState());
    symbol = next;
    render();
    if (validSymbol(symbol)) load();
  }

  function load() {
    if ($("load").disabled) return;
    const requested = symbol;
    return loadPanel(api, panel, "/api/fundamentals/live?symbol=" + encodeURIComponent(requested), SCHEMA,
      data => data?.symbol === requested, () => {}, render);
  }
  $("load").addEventListener("click", load);
  return { update, render };
}
