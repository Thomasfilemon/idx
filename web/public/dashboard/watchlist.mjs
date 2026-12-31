import { createPanelState, loadPanel } from "./api.mjs";

const allowedSorts = new Set(["symbol", "price", "change_pct", "volume"]);
export const normalizeSymbol = (s) => String(s || "").trim().toUpperCase().replace(/\.JK$/, "");
export const validSymbol = (s) => /^[A-Z0-9][A-Z0-9-]{0,11}$/.test(s);

const sortRows = (items, sort) => [...items].sort((a, b) => {
  if (sort === "symbol") return a.symbol.localeCompare(b.symbol);
  const x = a[sort], y = b[sort];
  if (!Number.isFinite(x)) return Number.isFinite(y) ? 1 : a.symbol.localeCompare(b.symbol);
  if (!Number.isFinite(y)) return -1;
  return y - x || a.symbol.localeCompare(b.symbol);
});

export function createWatchlistPanel({ document, api, formatting, i18n, metaState, onSelect, onStatusChange, initialSymbol = "BBCA" }) {
  const $ = id => document.getElementById(id);
  const { number, money, signed, signedPercent, cls, date, quoteChange } = formatting;
  const { tr, setLocalizedMessage } = i18n;
  const symbols = ["BBCA", "BBRI", "TLKM"];
  const stockPage = document.body?.dataset?.page === "stock";
  // Reserve one slot for the inspected issuer within the existing 20-symbol API limit.
  const limit = stockPage ? 19 : 20;
  if (!stockPage && !symbols.includes(initialSymbol)) symbols.push(initialSymbol);
  let selected = initialSymbol, rows = [];
  let filter = "", sort = "symbol";
  const quotesPanel = createPanelState();
  const requestedSymbols = () => stockPage && !symbols.includes(selected) ? [...symbols, selected] : symbols;
  const catalogNames = new Map();
  let lastRequested = [];
  function selectStock(symbol, name) {
    if (name) catalogNames.set(symbol, name);
    if (symbol === selected) { render(); return; }
    selected = symbol;
    setLocalizedMessage($("watchlist-feedback"), () => "");
    render();
    onSelect();
    if (requestedSymbols().some(symbol => !lastRequested.includes(symbol))) loadQuotes();
  }
  function addToWatchlist(symbol, feedback) {
    if (symbols.includes(symbol)) return true;
    if (symbols.length >= limit) {
      setLocalizedMessage(feedback, () => tr("Watchlist sudah berisi ", "The watchlist already contains ") + limit + " ticker.");
      return false;
    }
    symbols.push(symbol);
    return true;
  }
  if (stockPage) $("watchlist-toggle").addEventListener("click", () => {
    const index = symbols.indexOf(selected);
    if (index !== -1) symbols.splice(index, 1);
    else if (!addToWatchlist(selected, $("watchlist-feedback"))) return;
    setLocalizedMessage($("watchlist-feedback"), () => "");
    render();
    // The selected quote remains in the same batch, so no request is needed.
  });

  // The same watchlist panel moves between the desktop grid and the compact
  // mobile slot. Both views use the existing symbols and selection handler.
  let renderQuickSwitch = () => {};
  if (stockPage) {
    const panel = $("watchlist-panel");
    const disclosure = $("watchlist-disclosure");
    const row = $("watchlist-quick-switch");
    const viewAll = $("watchlist-view-all");
    const mobile = document.defaultView.matchMedia("(max-width: 900px)");
    const desktopAnchor = document.createComment("Watchlist sidebar");
    panel.before(desktopAnchor);

    function syncDisclosure() {
      viewAll.setAttribute("aria-expanded", String(disclosure.open));
      $("watchlist-view-all-label").textContent = disclosure.open ? tr("Tutup", "Close") : tr("Lihat semua", "View all");
    }

    function revealSelected() {
      if (!mobile.matches) return;
      const active = row.querySelector('[aria-pressed="true"]');
      if (!active) return;
      const bounds = row.getBoundingClientRect();
      const chip = active.getBoundingClientRect();
      // Scroll only the ticker strip (not the page or the chart).
      if (chip.left < bounds.left + 2) row.scrollLeft += chip.left - bounds.left - 2;
      else if (chip.right > bounds.right - 2) row.scrollLeft += chip.right - bounds.right + 2;
    }

    function placePanel() {
      const focused = panel.contains(document.activeElement) ? document.activeElement : null;
      if (mobile.matches) $("watchlist-mobile-slot").append(panel);
      else desktopAnchor.after(panel);
      disclosure.open = !mobile.matches;
      panel.setAttribute("aria-labelledby", mobile.matches ? "watchlist-quick-heading" : "watchlist-heading");
      syncDisclosure();
      if (focused) {
        const target = focused.getClientRects().length ? focused : mobile.matches ? viewAll : $("watchlist-heading");
        target.focus({ preventScroll: true });
      }
      revealSelected();
    }

    viewAll.addEventListener("click", () => {
      disclosure.open = !disclosure.open;
      syncDisclosure();
    });
    disclosure.addEventListener("toggle", syncDisclosure);
    mobile.addEventListener("change", placePanel);
    placePanel();

    renderQuickSwitch = () => {
      const chips = [...row.children];
      const membershipChanged = chips.length !== symbols.length || chips.some((chip, i) => chip.dataset.quickSymbol !== symbols[i]);
      if (membershipChanged) {
        const focused = row.contains(document.activeElement) ? document.activeElement.dataset.quickSymbol : null;
        row.replaceChildren(...symbols.map(symbol => {
          const chip = document.createElement("button");
          chip.type = "button";
          chip.dataset.quickSymbol = symbol;
          chip.textContent = symbol;
          chip.addEventListener("click", () => selectStock(symbol));
          return chip;
        }));
        if (focused) ([...row.children].find(chip => chip.dataset.quickSymbol === focused) || viewAll).focus({ preventScroll: true });
      }
      const changed = ![...row.children].some(chip => chip.dataset.quickSymbol === selected && chip.getAttribute("aria-pressed") === "true");
      for (const chip of row.children) chip.setAttribute("aria-pressed", String(chip.dataset.quickSymbol === selected));
      row.hidden = !symbols.length;
      $("watchlist-quick-empty").hidden = Boolean(symbols.length);
      syncDisclosure();
      if (membershipChanged || changed) revealSelected();
    };
  }

  function renderList() {
    const focusedStock = document.activeElement;
    const focusedTicker = focusedStock?.dataset?.ticker;
    const watched = stockPage ? symbols.map(symbol => rows.find(row => row.symbol === symbol) || { symbol, name: catalogNames.get(symbol) }) : rows;
    const visible = sortRows(watched.filter(q => q.symbol.toUpperCase().includes(filter) || String(q.name || "").toUpperCase().includes(filter)), sort);
    const list = visible.map(q => {
      const b = document.createElement("button"); b.type = "button";
      b.dataset.ticker = q.symbol;
      b.setAttribute("aria-pressed", String(q.symbol === selected));
      b.className = "stock" + (q.symbol === selected ? " selected" : "");
      const left = document.createElement("div"), right = document.createElement("div"); right.className = "stock-right";
      const ticker = document.createElement("div"); ticker.className = "ticker"; ticker.textContent = q.symbol;
      const company = document.createElement("div"); company.className = "company"; company.textContent = q.name || tr("Nama belum tersedia", "Name unavailable");
      const price = document.createElement("div"); price.className = "price"; price.textContent = money(q.price);
      const change = document.createElement("div"); change.className = "change " + cls(q.change_pct); change.textContent = stockPage ? signedPercent(q.change_pct) : signed(q.change_pct, "%");
      left.append(ticker, company); right.append(price, change); b.append(left, right);
      b.addEventListener("click", () => {
        if (stockPage) { selectStock(q.symbol); return; }
        if (selected === q.symbol) return;
        selected = q.symbol;
        renderList();
        renderDetail();
        onSelect();
      });
      return b;
    });
    $("stocks").replaceChildren(...list);
    $("stocks").setAttribute("data-loading", String(quotesPanel.loading && !list.length));
    if (focusedTicker) list.find(button => button.dataset.ticker === focusedTicker)?.focus({ preventScroll: true });
    $("empty").textContent = !visible.length && !quotesPanel.loading && !quotesPanel.error ? (filter && watched.length ? tr("Tidak ada saham yang cocok dengan pencarian.", "No stocks match your search.") : tr("Data saham belum tersedia.", "Stock data is unavailable.")) : "";
  }
  function renderDetail() {
    const q = rows.find(x => x.symbol === selected);
    for (const id of ["detail-price", "detail-change", "detail-volume", "detail-time"]) {
      $(id).setAttribute("data-loading", String(quotesPanel.loading && !q));
    }
    $("detail-title").textContent = selected + (stockPage ? "" : tr(" · Detail saham", " · Stock details"));
    $("detail-name").textContent = q?.name || catalogNames.get(selected) || tr("Data belum tersedia", "Data unavailable");
    $("detail-source").textContent = (stockPage && !q ? null : quotesPanel.meta?.provider) || "—";
    $("detail-price").textContent = money(q?.price);
    $("detail-change").textContent = stockPage
      ? (Number.isFinite(q?.change) ? signed(q.change) + (Number.isFinite(q.change_pct) ? " (" + signedPercent(q.change_pct) + ")" : "") : signedPercent(q?.change_pct))
      : quoteChange(q?.change, q?.change_pct);
    $("detail-change").className = cls(q?.change_pct);
    $("detail-volume").textContent = number(q?.volume);
    $("detail-time").textContent = date(q?.market_time);
    if (stockPage) {
      const watched = symbols.includes(selected);
      const toggle = $("watchlist-toggle");
      toggle.setAttribute("aria-pressed", String(watched));
      toggle.textContent = watched ? tr("Hapus dari watchlist", "Remove from watchlist") : tr("Tambah ke watchlist", "Add to watchlist");
    }
  }
  function render() {
    renderList();
    renderDetail();
    renderQuickSwitch();
    $("retry-quotes").hidden = !quotesPanel.error;
    const missing = quotesPanel.meta && !quotesPanel.loading && !quotesPanel.error ? requestedSymbols().filter(s => !rows.some(q => q.symbol === s)) : [];
    $("notice").textContent = metaState(quotesPanel) + (missing.length ? tr(" · Tidak ditemukan: ", " · Not found: ") + missing.join(", ") : "");
  }
  function refresh() {
    render();
    onStatusChange();
  }
  function loadQuotes() {
    lastRequested = [...requestedSymbols()];
    return loadPanel(api, quotesPanel, "/api/quote?symbols=" + encodeURIComponent(requestedSymbols().join(",")),
      "idx.quotes.v1", Array.isArray, data => {
        rows = (data ?? []).filter(x => x && typeof x.symbol === "string")
          .map(x => ({ ...x, symbol: normalizeSymbol(x.symbol) }));
      }, refresh);
  }

  let issuerCatalog;
  let issuerSearchId = 0;
  function loadIssuerCatalog() {
    issuerCatalog ??= api.get("./issuer-catalog.json?v=" + encodeURIComponent(document.querySelector('meta[name="idx-build"]')?.content || ""), undefined, "")
      .then(data => {
        if (!Array.isArray(data) || !data.length || !data.every(issuer =>
          typeof issuer?.symbol === "string" && validSymbol(issuer.symbol) && typeof issuer.name === "string")) {
          throw Error("Katalog emiten tidak valid");
        }
        return data;
      })
      .catch(error => {
        issuerCatalog = undefined;
        throw error;
      });
    return issuerCatalog;
  }
  $("issuer-query").addEventListener("input", () => {
    issuerSearchId++;
    $("issuer-results").replaceChildren();
    $("issuer-results").setAttribute("data-loading", "false");
    setLocalizedMessage($("issuer-status"), () => "");
  });
  $("issuer-search").addEventListener("submit", async event => {
    event.preventDefault();
    const id = ++issuerSearchId;
    const query = $("issuer-query").value.trim().toUpperCase();
    const ticker = normalizeSymbol(query);
    const status = $("issuer-status");
    const results = $("issuer-results");
    results.replaceChildren();
    results.setAttribute("data-loading", "false");
    if (query.length < 2) {
      setLocalizedMessage(status, () => tr("Masukkan minimal 2 karakter.", "Enter at least 2 characters."));
      return;
    }
    setLocalizedMessage(status, () => tr("Memuat katalog emiten…", "Loading issuer catalog…"));
    results.setAttribute("data-loading", "true");
    try {
      const catalog = await loadIssuerCatalog();
      if (id !== issuerSearchId) return;
      const rank = issuer => issuer.symbol === ticker ? 0 : issuer.symbol.startsWith(ticker) ? 1 : 2;
      const matches = catalog.filter(issuer => rank(issuer) < 2 || issuer.name.toUpperCase().includes(query))
        .sort((a, b) => rank(a) - rank(b) || a.symbol.localeCompare(b.symbol));
      const buttons = matches.slice(0, 8).map(issuer => {
        const button = document.createElement("button");
        button.type = "button";
        button.className = "stock";
        button.textContent = issuer.symbol + " · " + issuer.name;
        button.addEventListener("click", () => {
          if (stockPage) {
            $("issuer-query").value = issuer.symbol;
            $("issuer-query").focus();
            results.replaceChildren();
            setLocalizedMessage(status, () => "");
            selectStock(issuer.symbol, issuer.name);
            return;
          }
          $("symbol").value = issuer.symbol;
          $("symbol").removeAttribute("aria-invalid");
          setLocalizedMessage($("symbol-feedback"), () => "");
          $("symbol").focus();
        });
        return button;
      });
      results.replaceChildren(...buttons);
      setLocalizedMessage(status, () => matches.length ? tr("Menampilkan ", "Showing ") + buttons.length + tr(" dari ", " of ") + matches.length + (stockPage ? tr(" hasil. Pilih emiten.", " results. Select an issuer.") : tr(" hasil. Pilih emiten untuk mengisi ticker.", " results. Select an issuer to fill the ticker field."))
        : tr("Emiten tidak ditemukan di katalog.", "No issuers found in the catalog."));
    } catch {
      if (id === issuerSearchId) setLocalizedMessage(status, () => tr("Katalog tidak tersedia. Coba cari lagi atau masukkan ticker secara manual.", "Catalog unavailable. Try again or enter a ticker manually."));
    } finally {
      if (id === issuerSearchId) results.setAttribute("data-loading", "false");
    }
  });

  $("symbol").addEventListener("input", () => {
    $("symbol").removeAttribute("aria-invalid");
    setLocalizedMessage($("symbol-feedback"), () => "");
  });
  $("add-stock").addEventListener("submit", e => {
    e.preventDefault();
    const input = $("symbol");
    const s = normalizeSymbol(input.value);
    const feedback = $("symbol-feedback");
    if (!validSymbol(s)) {
      setLocalizedMessage(feedback, () => tr("Masukkan ticker IDX yang valid, misalnya ASII.", "Enter a valid IDX ticker, such as ASII."));
      input.setAttribute("aria-invalid", "true");
      input.focus();
      return;
    }
    if (!addToWatchlist(s, feedback)) return;
    if (stockPage) {
      const wasSelected = selected === s;
      selectStock(s);
      input.value = "";
      input.removeAttribute("aria-invalid");
      setLocalizedMessage(feedback, () => "");
      // A newly added ticker may not yet have a quote. Selection normally fetches it.
      if (wasSelected && !rows.some(row => row.symbol === s) && !quotesPanel.loading) loadQuotes();
      return;
    }
    selected = s;
    onSelect();
    input.value = "";
    input.removeAttribute("aria-invalid");
    setLocalizedMessage(feedback, () => "");
    loadQuotes();
  });
  $("explorer-search").addEventListener("input", e => { filter = e.target.value.trim().toUpperCase(); renderList(); });
  $("explorer-sort").addEventListener("change", e => { sort = allowedSorts.has(e.target.value) ? e.target.value : "symbol"; renderList(); });
  function restore(symbol) {
    if (symbol === selected) return;
    if (stockPage) {
      selected = symbol;
      render();
      if (requestedSymbols().some(symbol => !lastRequested.includes(symbol))) loadQuotes();
      return;
    }
    selected = symbol;
    if (!symbols.includes(symbol)) {
      if (symbols.length === 20) symbols.pop();
      symbols.push(symbol);
      loadQuotes();
    } else render();
  }
  return { render, restore, load: loadQuotes, selected: () => selected, isLoading: () => quotesPanel.loading };
}
