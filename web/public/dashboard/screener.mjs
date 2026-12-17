const PAGE_SIZE = 25;

export function screenParams(values) {
  const filters = [];
  for (const key of ["price", "chg", "mcap", "volume", "pe", "div"]) {
    const value = values.get(key);
    if (value == null || value === "") continue;
    if (key === "pe") filters.push("pe>0", "pe<=" + value);
    else filters.push(key + ">=" + value);
  }
  return new URLSearchParams({
    filter: filters.join(","),
    sort: values.get("sort") || "mcap",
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

  function render() {
    const data = page?.data;
    prev.disabled = loading || !data || offset === 0;
    next.disabled = loading || data?.next_offset == null;
    const status = $("screen-status");
    results.replaceChildren();
    if (loading) {
      status.textContent = tr("Memuat penyaring saham…", "Loading screener…");
      return;
    }
    if (error) {
      status.textContent = error === 409
        ? tr("Snapshot sudah berubah. Terapkan filter lagi untuk memuat halaman pertama.", "Snapshot changed. Apply filters again to load the first page.")
        : tr("Data penyaring belum tersedia. Coba lagi.", "Screener data is unavailable. Try again.");
      if (error === 503) {
        const market = document.createElement("a");
        market.href = "./market.html";
        market.textContent = tr("Buka Ringkasan Pasar", "Open Market Overview");
        status.append(" ", market, tr(" lalu kembali ke Penyaring Saham.", " and return to the Screener."));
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
      page.stale ? tr("Snapshot lama", "Stale snapshot") : "",
      page.warnings?.length ? tr("Data mungkin tidak lengkap", "Data may be incomplete") : "",
      tr("Waktu data", "Data as of") + " " + formatting.date(data.as_of),
      tr("Diambil", "Fetched") + " " + formatting.date(page.fetched_at),
    ].filter(Boolean).join(" · ");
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
