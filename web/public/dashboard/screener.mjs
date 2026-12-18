import { watchSnapshotFreshness } from "./api.mjs";

const PAGE_SIZE = 25;
const PREVIEW_FIELDS = ["price", "chg"];

export function screenParams(values) {
  const filters = [];
  for (const key of PREVIEW_FIELDS) {
    const value = values.get(key);
    if (value != null && value !== "") filters.push(key + ">=" + value);
  }
  const sort = values.get("sort");
  return new URLSearchParams({
    filter: filters.join(","),
    sort: PREVIEW_FIELDS.includes(sort) ? sort : "price",
    ascending: String(values.get("direction") === "asc"),
    limit: String(PAGE_SIZE),
  });
}

export function initScreener({ document, api, i18n, tr, formatting }) {
  const $ = id => document.getElementById(id);
  const form = $("screen-form");
  const results = $("screen-results");
  const prev = $("screen-prev");
  const next = $("screen-next");
  let params = screenParams(new FormData(form));
  let page = null;
  let offset = 0;
  let controller;
  let loading = false;
  let error = 0;
  let stopFreshnessWatch = () => {};

  function render() {
    if (page?.data.valid_until && Date.parse(page.data.valid_until) <= Date.now()) {
      page = null;
      error = 409;
    }
    const data = page?.data;
    prev.disabled = loading || !data || offset === 0;
    next.disabled = loading || data?.next_offset == null;
    const status = $("screen-status");
    const coverage = $("screen-coverage");
    results.replaceChildren();
    coverage.replaceChildren();
    if (loading) {
      status.textContent = tr("Memuat penyaring saham…", "Loading screener…");
      return;
    }
    if (error) {
      if (error === 404) {
        for (const control of form.elements) control.disabled = true;
        status.textContent = tr("Penyaring saham masih dalam pratinjau terbatas.", "Stock Screener is in limited preview.");
      } else {
        status.textContent = error === 409
          ? tr("Snapshot sudah berubah atau kedaluwarsa. Terapkan filter lagi untuk memuat halaman pertama.", "Snapshot changed or expired. Apply filters again to load the first page.")
          : tr("Data penyaring yang masih berlaku belum tersedia. Coba lagi.", "A usable Screener snapshot is unavailable. Try again.");
      }
      return;
    }
    if (!data) return;
    const summary = tr(
      data.total_matches + " hasil · " + data.quoted + "/" + data.universe + " saham memiliki quote",
      data.total_matches + " matches · " + data.quoted + "/" + data.universe + " stocks quoted",
    );
    status.textContent = [
      summary, page.provider,
      page.stale || Date.parse(data.fresh_until) <= Date.now() ? tr("Snapshot lama", "Stale snapshot")
        : data.snapshot_status === "last_session" ? tr("Data sesi terakhir", "Last session data")
          : data.snapshot_status === "session_break" ? tr("Data sebelum jeda sesi", "Data before the session break") : "",
      page.warnings?.length ? tr("Data mungkin tidak lengkap", "Data may be incomplete") : "",
      tr("Waktu data", "Data as of") + " " + formatting.date(data.as_of),
      tr("Diambil", "Fetched") + " " + formatting.date(page.fetched_at),
    ].filter(Boolean).join(" · ");
    if (data.field_coverage) {
      const counts = [];
      const staleCounts = [];
      const sort = form.elements.namedItem("sort");
      for (const option of sort.options) {
        const count = data.field_coverage[option.value];
        const input = form.elements.namedItem(option.value);
        option.disabled = !PREVIEW_FIELDS.includes(option.value) || count === 0;
        input.disabled = option.disabled;
        if (count != null && count < data.quoted) {
          counts.push(option.textContent + " " + count + "/" + data.quoted);
        }
        const stale = data.field_freshness?.[option.value]?.stale;
        if (stale > 0 && !["price", "chg"].includes(option.value)) {
          staleCounts.push(option.textContent + " " + stale + "/" + count);
        }
      }
      if (sort.selectedOptions[0]?.disabled) {
        sort.value = Array.from(sort.options).find(option => !option.disabled)?.value ?? "";
      }
      coverage.textContent = [
        counts.length && tr("Cakupan data ", "Field coverage ") + counts.join(" · "),
        staleCounts.length && tr("Data tambahan lama atau tanpa waktu acuan pasti ", "Older supplementary values or unverified data times ") + staleCounts.join(" · "),
      ].filter(Boolean).join(" | ");
    }
    if (data.unavailable_fields?.length) {
      status.textContent += " · " + tr(
        "Data untuk filter atau urutan yang dipilih tidak tersedia. Sesuaikan pilihan dan terapkan lagi.",
        "Data for the selected filter or sort is unavailable. Adjust your selection and apply again.",
      );
    } else if (data.total_matches === 0) {
      status.textContent += tr(" · Tidak ada saham yang cocok.", " · No stocks match.");
    }
    for (const row of data.rows) {
      const trEl = document.createElement("tr");
      const name = document.createElement("td");
      const link = document.createElement("a");
      link.href = "./stock.html?" + new URLSearchParams({ symbol: row.symbol, range: "3mo" });
      link.textContent = row.name ? row.symbol + " · " + row.name : row.symbol;
      name.append(link);
      trEl.append(name);
      const format = new Intl.NumberFormat(document.documentElement.lang, { maximumFractionDigits: 2 });
      for (const value of [row.price, row.change_pct, row.market_cap, row.avg_volume_3m, row.pe_trailing, row.dividend_yield_pct]) {
        const cell = document.createElement("td");
        cell.textContent = Number.isFinite(value) ? format.format(value) : "—";
        if (Number.isFinite(value) && data.quote_times?.[row.symbol]) {
          cell.title = [data.quote_sources?.[row.symbol], formatting.date(data.quote_times[row.symbol])].filter(Boolean).join(" · ");
        }
        trEl.append(cell);
      }
      results.append(trEl);
    }
  }

  async function load(target = 0, pinned = false) {
    controller?.abort();
    const request = new AbortController();
    controller = request;
    const query = new URLSearchParams(params);
    if (pinned) {
      query.set("offset", String(target));
      query.set("snapshot", page.data.snapshot);
    }
    loading = true;
    error = 0;
    render();
    try {
      const body = await api.get("/api/screen?" + query, request.signal);
      if (body?.schema !== "idx.screen-page.v1" || !Array.isArray(body.data?.rows)) throw Error("Invalid screen response");
      if (controller !== request) return;
      page = body;
      offset = target;
      stopFreshnessWatch();
      stopFreshnessWatch = watchSnapshotFreshness(body.data, render);
    } catch (cause) {
      if (controller !== request) return;
      page = null;
      error = cause.status || 500;
    } finally {
      if (controller === request) {
        loading = false;
        render();
      }
    }
  }

  i18n.bind(render);
  form.addEventListener("submit", event => {
    event.preventDefault();
    params = screenParams(new FormData(form));
    load();
  });
  prev.addEventListener("click", () => load(Math.max(0, offset - PAGE_SIZE), true));
  next.addEventListener("click", () => load(page.data.next_offset, true));
  load();
}
