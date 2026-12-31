import { ensureEnvelope } from "./api.mjs";
import { validHistory, completeOhlc, historyGeometry, historyPosition, historicalRecords } from "./history-data.mjs";
import { createRangeControl } from "./range.mjs";
import { BackendStartupError } from "./readiness.mjs";

const RECORDS_PER_PAGE = 7;

export function createHistoryPanel({ document, api, formatting, i18n, selectedSymbol, rangeControl = createRangeControl(document.getElementById("history-range")) }) {
  const $ = id => document.getElementById(id);
  const { number, money, date } = formatting;
  const { tr, setLocalizedMessage } = i18n;
  const stockPage = document.body?.dataset?.page === "stock";
  const controls = stockPage ? $("indicator-controls") : null;
  const selectedIndicators = () => Array.from(controls?.querySelectorAll("input:checked") || [], input => input.value);
  controls?.addEventListener("change", () => {
    chart?.setIndicators(selectedIndicators());
    showHistoryObservation();
  });
  let historyData;
  let geometry;
  let historyRequest;
  let historyKey = "";
  let tableDirty = true;
  let recordLimit = RECORDS_PER_PAGE;
  let sortKey;
  let sortDirection;
  let chart;
  let chartVersion = 0;
  let historySource;
  let olderLoading = false;
  let preferredMode = "candlestick";
  let manualSelection = false;
  const host = $("financial-chart");
  const records = $("history-records");
  const moreRecords = stockPage ? $("history-records-more") : null;
  const sortColumns = stockPage ? ["close", "adjusted_close", "volume"].map(key => {
    const button = $("history-sort-" + key);
    const heading = $(button.id + "-heading");
    button.addEventListener("click", () => {
      if (sortKey !== key) {
        sortKey = key;
        sortDirection = -1;
      } else if (sortDirection === -1) sortDirection = 1;
      else sortKey = undefined;
      tableDirty = true;
      renderTable();
    });
    return { key, button, heading };
  }) : [];
  moreRecords?.addEventListener("click", () => {
    if (!historyData || olderLoading) return;
    if (recordLimit < historyData.points.length) {
      recordLimit += RECORDS_PER_PAGE;
      tableDirty = true;
      renderTable();
    } else {
      loadOlder(true);
    }
  });
  function updateRecordsButton() {
    if (!moreRecords || !historyData) return;
    const hasMore = recordLimit < historyData.points.length || Boolean(historyData.next_before);
    if (!hasMore && document.activeElement === moreRecords) $("history-records-summary").focus();
    moreRecords.hidden = !hasMore;
    moreRecords.setAttribute("aria-disabled", String(olderLoading));
    $("history-records-more-label").textContent = olderLoading
      ? tr("Memuat histori sebelumnya…", "Loading earlier history…")
      : tr("Lihat lebih banyak data historis", "Show more historical records");
  }
  function clearChart() {
    chartVersion++;
    chart?.remove();
    chart = undefined;
    host.hidden = true;
    $("history-data").classList.remove("interactive");
  }
  function chartMode(points) {
    const available = points.every(completeOhlc);
    const mode = available ? preferredMode : "line";
    const selector = $("history-style");
    selector.value = mode;
    selector.disabled = !available;
    const status = $("history-chart-status");
    setLocalizedMessage(status, () => available ? "" : tr(
      "OHLC belum lengkap. Grafik garis memakai harga penutupan.",
      "OHLC is incomplete. The line chart uses closing prices."));
    return mode;
  }
  async function drawChart(visibleRange) {
    clearChart();
    const version = chartVersion;
    const { points } = historyData;
    const mode = chartMode(points);
    const status = $("history-chart-status");
    try {
      const { createFinancialChart } = await import("./financial-chart.mjs");
      if (chartVersion !== version) return;
      host.hidden = false;
      chart = createFinancialChart(host, points, mode, document.documentElement.lang, index => {
        if (index == null && manualSelection) return;
        if (index != null) manualSelection = false;
        $("history-point").value = String(index ?? historyData.points.length - 1);
        showHistoryObservation();
      }, historyData.next_before ? () => loadOlder() : undefined, visibleRange, stockPage);
      if (controls && historyData.calculation) chart.setIndicators(selectedIndicators());
      $("history-data").classList.add("interactive");
    } catch {
      if (chartVersion !== version) return;
      host.hidden = true;
      setLocalizedMessage(status, () => tr("Grafik interaktif tidak tersedia. Harga dan volume tersedia di bawah.",
        "Interactive chart unavailable. Prices and volumes are shown below."));
    }
  }
  $("history-style").addEventListener("change", event => {
    preferredMode = event.target.value === "line" ? "line" : "candlestick";
    if (historyData) drawChart(chart?.visibleRange());
  });
  const historyPrice = (value, currency) => currency === "IDR" ? money(value)
    : number(value) + (currency && Number.isFinite(value) ? " " + currency : "");
  function renderLabels({ points, currency, range }) {
    const { low, high, maxVolume } = geometry;
    const weekly = range === "all";
    if (stockPage) $("history-interval").textContent = weekly ? tr("Mingguan", "Weekly") : tr("Harian", "Daily");
    if ($("weekly-notice")) $("weekly-notice").hidden = !weekly;
    if ($("daily-notice")) $("daily-notice").hidden = weekly;
    const first = points[0].date, last = points.at(-1).date;
    setHistoryDate("history-range-start", first);
    setHistoryDate("history-range-end", last);
    $("history-range-count").textContent = " · " + number(points.length)
      + (weekly ? tr(" minggu dengan data", " weeks with data") : tr(" hari dengan data", " days with data"))
      + (points.some(point => point.provisional) ? tr(" · * Periode belum selesai saat data diambil", " · * Period incomplete when fetched") : "");
    $("history-price-range").textContent = (stockPage ? "" : tr("Rentang penutupan · ", "Closing price range · "))
      + historyPrice(low, currency) + " – " + historyPrice(high, currency);
    const hasVolume = maxVolume > 0 || (stockPage && points.some(point => point.volume === 0));
    $("history-volume-range").textContent = hasVolume
      ? (stockPage ? tr("Tertinggi · ", "Highest · ") : tr("Volume tertinggi · ", "Highest volume · "))
        + number(maxVolume) + tr(" saham", " shares")
      : tr("Volume tidak tersedia.", "Volume unavailable.");
    $("history-currency").textContent = currency
      ? stockPage
        ? currency + (currency === "IDR" ? tr(" (Rupiah Indonesia)", " (Indonesian Rupiah)") : "")
        : tr("Mata uang · ", "Currency · ") + currency
      : tr("Mata uang tidak dilaporkan provider.", "Currency not reported by the provider.");
    if (stockPage) {
      setHistoryDate("history-first-date", first);
      setHistoryDate("history-last-date", last);
      updateRecordsButton();
    }
    const slider = $("history-point");
    const previousIndex = Number(slider.value);
    slider.max = String(points.length - 1);
    slider.value = String(Number.isInteger(previousIndex) && previousIndex >= 0 && previousIndex < points.length
      ? previousIndex : points.length - 1);
    slider.disabled = points.length === 1;
    showHistoryObservation();
    tableDirty = true;
    renderTable();
  }
  function setHistoryDate(id, value) {
    const time = $(id);
    time.dateTime = value;
    time.textContent = value;
  }
  function renderTable() {
    if (!historyData || !tableDirty || !records.open) return;
    const { points, range } = historyData;
    const data = stockPage
      ? historicalRecords(points, sortKey, sortDirection, range === "all").slice(0, recordLimit)
      : [...points].reverse().map(point => ({ point }));
    const tableRows = data.map(({ point, movement }) => {
      const row = document.createElement("tr");
      for (const value of [point.date + (point.provisional ? " *" : ""), number(point.close), number(point.adjusted_close), number(point.volume)]) {
        const cell = document.createElement("td");
        cell.textContent = value;
        row.append(cell);
      }
      if (movement) {
        const arrow = document.createElement("span");
        arrow.className = "history-movement " + (movement > 0 ? "positive" : "negative");
        arrow.setAttribute("role", "img");
        const label = movement > 0
          ? tr("Naik dari penutupan sebelumnya", "Up from previous close")
          : tr("Turun dari penutupan sebelumnya", "Down from previous close");
        arrow.setAttribute("aria-label", label);
        arrow.title = label;
        arrow.textContent = movement > 0 ? "▴" : "▾";
        row.children[1].append(arrow);
      }
      return row;
    });
    $("history-rows").replaceChildren(...tableRows);
    if (stockPage) {
      $("history-record-count").textContent = tr(
        number(data.length) + " data ditampilkan",
        number(data.length) + (data.length === 1 ? " record shown" : " records shown"));
      const dateHeading = $("history-date-heading");
      if (sortKey) dateHeading.removeAttribute("aria-sort");
      else dateHeading.setAttribute("aria-sort", "descending");
      for (const { key, button, heading } of sortColumns) {
        const active = sortKey === key;
        const label = button.firstElementChild.textContent;
        let action = tr("urutkan dari tertinggi", "sort highest first");
        if (active) {
          heading.setAttribute("aria-sort", sortDirection === -1 ? "descending" : "ascending");
          action = sortDirection === -1 ? tr("urutkan dari terendah", "sort lowest first")
            : tr("urutkan berdasarkan tanggal terbaru", "sort by newest date");
        } else heading.removeAttribute("aria-sort");
        button.setAttribute("aria-label", label + " · " + action);
        button.lastElementChild.textContent = active ? (sortDirection === -1 ? "↓" : "↑") : "↕";
      }
      updateRecordsButton();
    }
    tableDirty = false;
  }
  function showHistoryObservation() {
    if (!historyData) return;
    const { points, currency } = historyData;
    const slider = $("history-point");
    const point = points[Number(slider.value)];
    if (!point) return;
    const x = historyPosition(points, point);
    $("history-price-guide").setAttribute("d", "M" + x + " 0v116");
    $("history-volume-guide").setAttribute("d", "M" + x + " 0v65");
    const label = point.date + " · " + tr("Penutupan ", "Close ") + historyPrice(point.close, currency)
      + (completeOhlc(point) ? " · " + tr("Buka ", "Open ") + historyPrice(point.open, currency)
        + " · " + tr("Tertinggi ", "High ") + historyPrice(point.high, currency)
        + " · " + tr("Terendah ", "Low ") + historyPrice(point.low, currency) : "")
      + " · " + tr("Volume ", "Volume ") + number(point.volume)
      + (point.provisional ? tr(" · Sementara saat data diambil (*)", " · Provisional when fetched (*)") : "");
    if (controls) {
      controls.disabled = !historyData.calculation;
      const row = point.indicators;
      const values = selectedIndicators().map(key => {
        const value = row?.[key];
        if (key === "macd" && value) return "MACD / Signal / Δ " +
          [value.line, value.signal, value.histogram].map(v => number(v)).join(" / ");
        return key.toUpperCase() + " " + number(value);
      });
      let reason = "";
      if (!historyData.calculation) reason = tr("Indikator tidak tersedia.", "Indicators unavailable.");
      else if (values.length && !row) reason = point.provisional
        ? tr("Periode sementara.", "Provisional period.")
        : tr("Observasi tidak memenuhi syarat.", "Observation is not eligible.");
      else if (values.length && selectedIndicators().some(key => row?.[key] == null))
        reason = number(row.observations) + (historyData.range === "all" ? tr(" minggu berurutan tersedia.", " consecutive weeks available.") : tr(" sesi berurutan tersedia.", " consecutive sessions available."));
      $("indicator-readout").textContent = [...values, reason].filter(Boolean).join(" · ") || tr("Tidak ada indikator aktif.", "No active indicators.");
    }
    slider.setAttribute("aria-valuetext", label);
    if (stockPage) {
      slider.style.setProperty("--history-progress", (Number(slider.value) / Math.max(1, Number(slider.max)) * 100) + "%");
      setHistoryDate("history-observation-date", point.date);
      $("history-provisional").hidden = !point.provisional;
      for (const key of ["close", "open", "high", "low"]) {
        const value = point[key];
        $("history-observation-" + key).textContent = historyPrice(Number.isFinite(value) && value > 0 ? value : null, currency);
      }
      $("history-observation-volume").textContent = number(point.volume);
    } else {
      $("history-observation-text").textContent = label;
    }
  }
  $("history-point").addEventListener("input", () => {
    manualSelection = true;
    showHistoryObservation();
    if (historyData) chart?.inspect(historyData.points[Number($("history-point").value)]);
  });
  records.addEventListener("toggle", renderTable);
  async function updateHistory(force = false) {
    if (document.body?.dataset?.page !== "stock" && !$("history-panel").open) {
      historyRequest?.abort();
      historyRequest = undefined;
      if ($("history-page-loading")) $("history-page-loading").hidden = true;
      if ($("history-loading")) $("history-loading").hidden = true;
      historyKey = "";
      return;
    }
    const symbol = selectedSymbol();
    if (document.body?.dataset?.page === "stock") $("chart-symbol").textContent = symbol;
    const range = rangeControl.get();
    const key = symbol + ":" + range;
    if (!force && key === historyKey) return;
    historyKey = key;
    olderLoading = false;
    recordLimit = RECORDS_PER_PAGE;
    sortKey = undefined;
    if (moreRecords) $("history-records-error").hidden = true;
    if ($("history-page-loading")) $("history-page-loading").hidden = true;
    if ($("history-page-error")) $("history-page-error").hidden = true;
    historyRequest?.abort();
    const request = new AbortController();
    historyRequest = request;
    const status = $("history-status");
    if (document.defaultView) clearChart();
    historyData = undefined;
    manualSelection = false;
    if (stockPage) $("history-chart-area").hidden = true;
    tableDirty = true;
    $("history-rows").replaceChildren();
    $("history-data").hidden = true;
    if ($("history-loading")) $("history-loading").hidden = false;
    $("history-retry").hidden = true;
    setLocalizedMessage(status, () => tr("Memuat histori ", "Loading history for ") + symbol + "…");
    try {
      const path = "/api/history?" + new URLSearchParams({ symbol, range });
      let response;
      if (stockPage) {
        try {
          response = await api.get(path + "&indicators=true", request.signal);
        } catch (error) {
          if (range === "all" || request.signal.aborted || ![400, 404, 502, 503].includes(error.status)) throw error;
          // Older API releases and providers without five-year history can still serve prices.
          response = await api.get(path, request.signal);
        }
      } else response = await api.get(path, request.signal);
      if (historyRequest !== request) return;
      const { data, provider, stale, cached, warnings, fetched_at } = ensureEnvelope(response, "idx.daily-history.v1",
        data => validHistory(data, symbol, range));
      if (!data.points.length) {
        setLocalizedMessage(status, () => tr("Belum ada data historis ", "No historical data for ") + symbol + tr(" untuk rentang ini.", " in this range."));
        return;
      }
      if (range === "all" && data.interval !== "1wk") throw Error("Expected weekly history");
      historyData = data;
      historySource = { provider, fetched_at };
      geometry = historyGeometry(data.points);
      $("history-price-path").setAttribute("d", geometry.pricePath);
      $("history-volume-path").setAttribute("d", geometry.volumePath);
      $("history-point").max = String(data.points.length - 1);
      $("history-point").value = String(data.points.length - 1);
      renderLabels(historyData);
      $("history-data").hidden = false;
      if (stockPage) $("history-chart-area").hidden = false;
      if (document.defaultView) drawChart();
      setLocalizedMessage(status, () => symbol + " · " + (provider || tr("Provider tidak diketahui", "Unknown provider"))
        + (stale ? tr(" · Data lama dari provider", " · Stale provider data") : cached ? tr(" · Respons dari cache", " · Cached response") : "")
        + (warnings?.length ? tr(" · Dapat berisi data tidak lengkap", " · Data may be incomplete") : "")
        + (fetched_at ? tr(" · Diambil ", " · Fetched ") + date(fetched_at) : ""));
    } catch (error) {
      if (historyRequest !== request) return;
      if (error instanceof BackendStartupError) {
        setLocalizedMessage(status, () => "");
        return;
      }
      setLocalizedMessage(status, () => tr("Histori ", "History for ") + symbol + tr(" belum dapat dimuat.", " could not be loaded."));
      $("history-retry").hidden = false;
    } finally {
      if (historyRequest === request && $("history-loading")) $("history-loading").hidden = true;
    }
  }
  async function loadOlder(fromRecords = false) {
    if (!historyData?.next_before || olderLoading) return;
    const request = historyRequest;
    const current = historyData;
    olderLoading = true;
    const errorStatus = $("history-page-error");
    const recordsError = moreRecords ? $("history-records-error") : null;
    if (errorStatus) errorStatus.hidden = true;
    if (recordsError) recordsError.hidden = true;
    updateRecordsButton();
    if ($("history-page-loading")) $("history-page-loading").hidden = false;
    try {
      const params = new URLSearchParams({ symbol: current.symbol, range: current.range, before: current.next_before, indicators: String(Boolean(current.calculation)) });
      const { data, provider, fetched_at } = ensureEnvelope(await api.get("/api/history?" + params, request.signal), "idx.daily-history.v1",
        data => validHistory(data, current.symbol, current.range) && data.interval === current.interval);
      if (request !== historyRequest) return;
      if (provider !== historySource.provider || fetched_at !== historySource.fetched_at) {
        throw Error("History snapshot changed; refresh to retrieve a consistent series");
      }
      if (data.currency !== current.currency || (data.next_before && data.next_before >= current.next_before) ||
          data.points.some(p => p.date >= current.points[0].date)) throw Error("Inconsistent history page");
      const points = [...data.points, ...current.points];
      historyData = { ...current, points, next_before: data.next_before };
      if (fromRecords && data.points.length) recordLimit += RECORDS_PER_PAGE;
      geometry = historyGeometry(points);
      $("history-price-path").setAttribute("d", geometry.pricePath);
      $("history-volume-path").setAttribute("d", geometry.volumePath);
      const slider = $("history-point");
      const selectedIndex = Number(slider.value) + data.points.length;
      slider.max = String(points.length - 1);
      slider.value = String(selectedIndex);
      renderLabels(historyData);
      if (data.points.length) {
        if (chart) chart.prependPoints(points, chartMode(points));
        else if (document.defaultView) drawChart();
      }
    } catch {
      if (request !== historyRequest) return;
      if (errorStatus) {
        setLocalizedMessage(errorStatus, () => tr(
          "Histori lama gagal dimuat. Geser ke tanggal lebih lama untuk mencoba lagi, atau perbarui data.",
          "Earlier history could not be loaded. Pan toward older dates to retry, or refresh data."));
        errorStatus.hidden = false;
      }
      if (recordsError) {
        setLocalizedMessage(recordsError, () => tr(
          "Histori lama gagal dimuat. Coba lagi atau perbarui data.",
          "Earlier history could not be loaded. Try again or refresh data."));
        recordsError.hidden = false;
      }
    } finally {
      if (request === historyRequest) {
        olderLoading = false;
        updateRecordsButton();
        if ($("history-page-loading")) $("history-page-loading").hidden = true;
      }
    }
  }
  $("history-panel").addEventListener("toggle", () => updateHistory());
  rangeControl.bind(() => updateHistory());
  $("history-retry").addEventListener("click", () => {
    rangeControl.focus();
    updateHistory(true);
  });
  return {
    update: updateHistory,
    render: () => {
      chart?.locale(document.documentElement.lang);
      if (historyData && !$("history-data").hidden) renderLabels(historyData);
    },
  };
}
