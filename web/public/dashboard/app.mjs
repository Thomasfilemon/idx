import { createApi } from "./api.mjs";
import { createFormatting } from "./format.mjs";
import { createI18n } from "./i18n.mjs";
import { createPanelStatus } from "./status.mjs";
import { createMarketPanel } from "./market.mjs";
import { createWatchlistPanel, normalizeSymbol, validSymbol } from "./watchlist.mjs";
import { createRangeControl } from "./range.mjs";
import { createHistoryPanel } from "./history.mjs";
import { createFundamentalsPanel } from "./fundamentals.mjs";
import { createLiveFundamentalsPanel } from "./fundamentals-live.mjs";

export function initDashboard({ document, fetch, storage }) {
  const $ = id => document.getElementById(id);
  const page = document.body?.dataset?.page || "dashboard";
  const browser = document.defaultView;
  if (page === "landing" && browser.location.hash === "#dashboard") {
    browser.location.replace("./dashboard.html#dashboard");
    return;
  }
  const formatting = createFormatting();
  const i18n = createI18n(document, storage, formatting);
  const { tr } = i18n;
  const startup = $("backend-startup");
  const startupRetry = $("backend-retry");
  let startupState;
  let startupError;
  let showStarting = false;
  let startupTimer;
  function renderStartup() {
    const failed = startupState === "failed";
    const starting = startupState === "checking" && showStarting;
    startup.classList?.toggle("backend-startup-visible", starting || failed);
    startupRetry.hidden = !failed;
    $("backend-startup-title").textContent = starting
      ? tr("Menyiapkan layanan data…", "Starting data service…")
      : failed ? tr("Layanan data belum tersedia", "Data service unavailable") : "";
    $("backend-startup-detail").textContent = starting
      ? page === "landing"
        ? tr("Menunggu respons server. Navigasi tetap bisa digunakan.",
          "Waiting for the service to respond. You can keep browsing.")
        : tr("Menunggu respons server. Data akan dimuat secara otomatis setelah server siap.",
          "Waiting for the service to respond. Data will load automatically once it is ready.")
      : failed
        ? startupError?.reason === "timeout"
          ? tr("Waktu tunggu server habis. Coba hubungkan ulang.",
            "The server took too long to respond. Try connecting again.")
          : startupError?.reason === "rate-limited"
            ? tr("Layanan membatasi permintaan. Coba hubungkan ulang nanti.",
              "The service is limiting requests. Try connecting again later.")
            : tr("Layanan data memberi respons yang tidak valid. Coba hubungkan ulang.",
              "The data service returned an unexpected response. Try connecting again.")
        : "";
  }
  const api = createApi(document, fetch, (state, error) => {
    clearTimeout(startupTimer);
    startupState = state;
    startupError = error;
    showStarting = false;
    renderStartup();
    if (state === "checking") {
      startupTimer = setTimeout(() => { showStarting = true; renderStartup(); }, 1_200);
    }
  });
  const wake = () => { api.readiness.start().catch(() => {}); };
  let reloadAfterStartup = wake;
  function retryStartup() {
    api.readiness.reset();
    reloadAfterStartup();
  }
  startupRetry.addEventListener("click", () => {
    ($("refresh") || document.querySelector?.('a[data-route="market"]'))?.focus();
    retryStartup();
  });
  let resumeStartup = false;
  browser?.addEventListener("pagehide", () => {
    resumeStartup = api.readiness.cancel();
    clearTimeout(startupTimer);
  });
  browser?.addEventListener("pageshow", event => {
    if (event.persisted && resumeStartup) {
      resumeStartup = false;
      retryStartup();
    }
  });
  const metaState = createPanelStatus({ tr, date: formatting.date });
  const context = { document, api, formatting, i18n, tr, metaState };
  if (page === "landing") {
    i18n.bind(renderStartup);
    wake();
    return;
  }
  const stockPage = page === "stock";
  const readRoute = () => {
    const params = new URLSearchParams(browser.location.search);
    const symbol = normalizeSymbol(params.get("symbol"));
    const range = params.get("range");
    return { symbol: validSymbol(symbol) ? symbol : "BBCA",
      range: ["3w", "1mo", "3mo", "ytd", "1y", "3y", "all"].includes(range) ? range : "1mo" };
  };
  const route = stockPage ? readRoute() : {};
  const market = page === "stock" ? null : createMarketPanel({ ...context, onStatusChange: renderRefresh });
  const watchlist = page === "market" ? null : createWatchlistPanel({ ...context,
    initialSymbol: route.symbol, onStatusChange: renderRefresh,
    onSelect: () => { saveRoute("pushState"); history.update(); fundamentals?.update(); liveFundamentals?.update(); },
  });
  const rangeControl = watchlist && createRangeControl($("history-range"));
  const history = watchlist && createHistoryPanel({ ...context, selectedSymbol: watchlist.selected, rangeControl });
  const fundamentals = stockPage ? createFundamentalsPanel({ ...context, selectedSymbol: watchlist.selected }) : null;
  const liveFundamentals = stockPage && $("live-fundamentals")
    ? createLiveFundamentalsPanel({ ...context, selectedSymbol: watchlist.selected }) : null;
  function saveRoute(method) {
    if (!stockPage) return;
    const url = new URL(browser.location.href);
    url.searchParams.set("symbol", watchlist.selected());
    url.searchParams.set("range", rangeControl.get());
    if (url.href !== browser.location.href) browser.history[method](null, "", url);
  }
  if (stockPage) {
    $("watchlist-disclosure").open = browser.matchMedia("(min-width: 901px)").matches;
    rangeControl.set(route.range);
    history.update();
    fundamentals.update();
    liveFundamentals?.update();
    saveRoute("replaceState");
    rangeControl.bind(() => saveRoute("pushState"));
    browser.addEventListener("popstate", () => {
      const route = readRoute();
      rangeControl.set(route.range);
      watchlist.restore(route.symbol);
      saveRoute("replaceState");
      history.update();
      fundamentals.update();
      liveFundamentals?.update();
    });
  }
  function renderRefresh() {
    const loading = Boolean(market?.isLoading() || watchlist?.isLoading());
    $("refresh").setAttribute("aria-disabled", String(loading));
    $("refresh-label").textContent = loading ? tr("Memuat data…", "Loading data…") : tr("Perbarui data", "Refresh data");
  }
  function load() {
    market?.load();
    watchlist?.load();
  }
  reloadAfterStartup = () => {
    load();
    history?.update(true);
    fundamentals?.update(true);
    liveFundamentals?.update(true);
  };
  $("refresh").addEventListener("click", () => {
    if (startupState === "failed") {
      retryStartup();
      return;
    }
    if (!market?.isLoading() && !watchlist?.isLoading()) {
      load();
      if (stockPage) {
        history.update(true);
        fundamentals.update(true);
      }
    }
  });
  $("retry-market")?.addEventListener("click", () => {
    $("refresh").focus();
    market?.load();
  });
  $("retry-quotes")?.addEventListener("click", () => {
    $(stockPage ? "issuer-query" : "symbol").focus();
    watchlist?.load();
  });
  i18n.bind(() => {
    renderStartup();
    market?.render();
    watchlist?.render();
    history?.render();
    if (stockPage) fundamentals.render();
    liveFundamentals?.render();
    renderRefresh();
  });
  load();
}
