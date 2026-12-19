import { createPanelState, loadPanel } from "./api.mjs";
import { calendarDay } from "./history-data.mjs";

const SCHEMA = "idx.fundamentals.snapshot.v1";

function validReport(data, symbol) {
  if (data?.symbol !== symbol) return false;
  const snapshot = data.snapshot;
  return snapshot === null || (snapshot?.kind === "historical_pilot" && snapshot.period === "annual"
    && calendarDay(snapshot.period_end) !== null && calendarDay(snapshot.verified_on) !== null
    && (snapshot.market_as_of === null || calendarDay(snapshot.market_as_of) !== null)
    && snapshot.metrics && snapshot.sources);
}

export function createFundamentalsPanel({ document, api, formatting, tr, selectedSymbol }) {
  const $ = id => document.getElementById(id);
  const panel = createPanelState();
  const section = $("fundamentals");
  let symbol;

  function render() {
    const snapshot = panel.meta?.data.snapshot;
    const status = $("fundamentals-status");
    section.setAttribute("aria-busy", String(panel.loading));
    $("fundamentals-data").hidden = !snapshot;
    $("fundamentals-retry").hidden = !panel.error;
    status.textContent = panel.loading
      ? tr("Memuat fundamental…", "Loading fundamentals…")
      : panel.error
        ? snapshot
          ? tr("Gagal memuat ulang. Snapshot sebelumnya masih ditampilkan.", "Refresh failed. Showing the previous snapshot.")
          : tr("Gagal memuat data fundamental.", "Could not load fundamentals.")
        : panel.meta && !snapshot
          ? tr("Belum ada snapshot fundamental untuk saham ini.", "No fundamentals snapshot for this stock.")
          : panel.meta?.stale
            ? tr("Snapshot tersimpan mungkin sudah usang.", "The cached snapshot may be stale.")
            : "";

    if (!snapshot) return;
    const date = value => new Intl.DateTimeFormat(tr("id-ID", "en-GB"), {
      dateStyle: "medium", timeZone: "UTC",
    }).format(new Date(value));

    $("fundamentals-period").textContent = tr("Tahun buku berakhir ", "Fiscal year ended ")
      + date(snapshot.period_end)
      + (snapshot.market_as_of ? tr(" · Harga penutupan ", " · Market close ") + date(snapshot.market_as_of) : "");
    $("fundamentals-verified").textContent = tr("Diverifikasi ", "Verified ") + date(snapshot.verified_on);

    const metrics = snapshot.metrics;
    const multiple = n => Number.isFinite(n) ? formatting.number(n) + "×" : "—";
    $("fundamentals-eps").textContent = formatting.money(metrics.eps_basic_idr_per_share);
    $("fundamentals-pe").textContent = multiple(metrics.pe_fiscal_close_multiple);
    $("fundamentals-pb").textContent = multiple(metrics.price_to_book_multiple);
    const cap = metrics.market_cap_idr;
    $("fundamentals-cap").textContent = Number.isFinite(cap)
      ? formatting.money(cap / 1e12) + tr(" T", " tn")
      : "—";

    const links = [];
    for (const [key, label] of [
      ["statements", tr("Laporan keuangan", "Financial statements")],
      ["equity", tr("Ekuitas", "Equity")],
      ["shares", tr("Informasi saham", "Share information")],
    ]) {
      const url = snapshot.sources[key];
      if (typeof url !== "string" || !url.startsWith("https://")) continue;
      if (links.length) links.push(" · ");
      const link = document.createElement("a");
      link.href = url;
      link.textContent = label;
      links.push(link);
    }
    $("fundamentals-sources").replaceChildren(...links);
  }

  function update(force = false) {
    const next = selectedSymbol();
    if (!force && next === symbol) return;
    if (next !== symbol) panel.meta = null;
    symbol = next;
    return loadPanel(api, panel, "/api/fundamentals?symbol=" + encodeURIComponent(next), SCHEMA,
      data => validReport(data, next),
      () => {}, render);
  }

  $("fundamentals-retry").addEventListener("click", () => update(true));
  return { update, render };
}
