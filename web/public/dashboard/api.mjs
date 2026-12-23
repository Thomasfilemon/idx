import { BackendStartupError, createReadiness, readHealth, withAbort } from "./readiness.mjs";

export function createApi(document, fetchImpl, onReadiness = () => {}, startupTiming) {
  const apiBase = document.querySelector('meta[name="idx-api-base"]')?.content.trim().replace(/\/+$/, "") || "";
  async function request(url, signal, timeoutMs, read, options) {
    signal?.throwIfAborted();
    const timeout = new AbortController();
    const timer = setTimeout(() => timeout.abort(), timeoutMs);
    const abort = () => timeout.abort();
    signal?.addEventListener("abort", abort, { once: true });
    try {
      const response = await fetchImpl(url, { ...options, signal: timeout.signal, headers: { Accept: "application/json" } });
      return await read(response);
    } finally { clearTimeout(timer); signal?.removeEventListener("abort", abort); }
  }

  const readiness = createReadiness((signal, timeoutMs) =>
    request(apiBase + "/healthz", signal, timeoutMs, readHealth, { cache: "no-store", redirect: "manual" }),
  onReadiness, startupTiming);

  async function get(path, signal, base = apiBase) {
    signal?.throwIfAborted();
    if (base === apiBase && path.startsWith("/api/")) {
      await withAbort(readiness.start(), signal);
    }
    return request(base + path, signal, 90_000, async response => {
      if (!response.ok) {
        const failure = Object.assign(Error("HTTP " + response.status), { status: response.status });
        try {
          const body = await response.json();
          if (typeof body?.error?.code === "string") failure.code = body.error.code;
        } catch {
          // A gateway or an older API may return a non-JSON error.
        }
        throw failure;
      }
      const body = await response.json();
      if (body?.error) throw Error(body.error.message || "API error");
      return body;
    });
  }
  return { get, readiness };
}

export function createPanelState() {
  return { meta: null, loading: false, error: "", controller: null };
}

export const ensureEnvelope = (body, schema, isValid) => {
  if (!body || body.schema !== schema || !isValid(body.data)) {
    throw Error("Schema mismatch", { cause: { schema } });
  }
  return body;
};

export async function loadPanel(api, panel, path, schema, isValid, accept, render) {
  panel.controller?.abort();
  const controller = new AbortController();
  panel.controller = controller;
  panel.loading = true;
  panel.error = "";
  render();
  try {
    const body = ensureEnvelope(await api.get(path, controller.signal), schema, isValid);
    if (panel.controller !== controller) return;
    panel.meta = body;
    accept(body.data);
  } catch (e) {
    if (panel.controller !== controller) return;
    if (!(e instanceof BackendStartupError)) panel.error = e;
  }
  panel.loading = false;
  render();
}
