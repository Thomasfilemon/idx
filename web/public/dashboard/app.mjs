import { createApi } from "./api.mjs";
import { createFormatting } from "./format.mjs";
import { createI18n } from "./i18n.mjs";
import { createPanelStatus } from "./status.mjs";
import { createMarketPanel } from "./market.mjs";
import { createWatchlistPanel, normalizeSymbol, validSymbol } from "./watchlist.mjs";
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
  const api = createApi(document, fetch);
  const formatting = createFormatting();
  const i18n = createI18n(document, storage, formatting);
  const { tr } = i18n;
  const metaState = createPanelStatus({ tr, date: formatting.date });
  const context = { document, api, formatting, i18n, tr, metaState };
  if (page === "landing") {
    i18n.bind(() => {});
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
  const history = watchlist && createHistoryPanel({ ...context, selectedSymbol: watchlist.selected });
  const fundamentals = stockPage ? createFundamentalsPanel({ ...context, selectedSymbol: watchlist.selected }) : null;
  // The private panel requires an explicit preview build and a loopback origin.
  // A public build has no panel and must never request the private endpoint.
  const liveFundamentals = stockPage && $("live-fundamentals")
    && browser.location.hostname === "127.0.0.1"
    && document.querySelector('meta[name="idx-api-base"]')?.content === ""
    ? createLiveFundamentalsPanel({ ...context, selectedSymbol: watchlist.selected }) : null;
  function saveRoute(method) {
    if (!stockPage) return;
    const url = new URL(browser.location.href);
    url.searchParams.set("symbol", watchlist.selected());
    url.searchParams.set("range", $("history-range").value);
    if (url.href !== browser.location.href) browser.history[method](null, "", url);
  }
  if (stockPage) {
    $("history-range").value = route.range;
    history.update();
    fundamentals.update();
    liveFundamentals?.update();
    saveRoute("replaceState");
    $("history-range").addEventListener("change", () => saveRoute("pushState"));
    browser.addEventListener("popstate", () => {
      const route = readRoute();
      $("history-range").value = route.range;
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
  $("refresh").addEventListener("click", () => {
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
    $("symbol").focus();
    watchlist?.load();
  });
  i18n.bind(() => {
    market?.render();
    watchlist?.render();
    history?.render();
    if (stockPage) fundamentals.render();
    liveFundamentals?.render();
    renderRefresh();
  });
  load();
}
