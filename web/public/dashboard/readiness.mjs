const RETRY_DELAYS = [1_000, 2_000, 4_000, 8_000, 12_000];
const GATEWAY_STATUSES = new Set([408, 502, 503, 504]);

export class BackendStartupError extends Error {
  constructor(reason) {
    super("Data service readiness: " + reason);
    this.reason = reason;
  }
}

export function withAbort(promise, signal) {
  if (!signal) return promise;
  return new Promise((resolve, reject) => {
    const abort = () => reject(signal.reason);
    if (signal.aborted) abort();
    else signal.addEventListener("abort", abort, { once: true });
    const finish = callback => value => {
      signal.removeEventListener("abort", abort);
      callback(value);
    };
    promise.then(finish(resolve), finish(reject));
  });
}

async function sleep(ms, signal) {
  let timer;
  try {
    await withAbort(new Promise(resolve => { timer = setTimeout(resolve, ms); }), signal);
  } finally {
    clearTimeout(timer);
  }
}

function retryAfter(value) {
  if (!value) return null;
  const delay = /^\d+$/.test(value) ? Number(value) * 1_000 : Date.parse(value) - Date.now();
  return Number.isFinite(delay) ? Math.max(0, delay) : null;
}

export async function readHealth(response) {
  const delay = retryAfter(response.headers.get("Retry-After"));
  if (response.headers.get("X-Render-Routing") === "hibernate-pending-wake"
      || GATEWAY_STATUSES.has(response.status)) {
    return delay ?? 0;
  }
  if (response.status === 429) {
    if (delay !== null) return delay;
    throw new BackendStartupError("rate-limited");
  }
  if (response.status !== 200) throw new BackendStartupError("invalid-response");

  if (response.headers.get("Content-Type")?.startsWith("text/html")) {
    const html = await response.text();
    // Some gateways return a loading document with HTTP 200 instead of JSON.
    if (/\brender\b/i.test(html) && /\b(?:waking up|starting up|service is loading)\b/i.test(html)) {
      return delay ?? 0;
    }
    throw new BackendStartupError("invalid-response");
  }
  try {
    const health = await response.json();
    if (health?.ok === true && health.service === "idx-api") return null;
  } catch (error) {
    if (!(error instanceof SyntaxError)) throw error;
  }
  throw new BackendStartupError("invalid-response");
}

export function createReadiness(probe, onState, {
  deadlineMs = 90_000, probeMs = 40_000, now = () => performance.now(),
} = {}) {
  let operation;
  let controller;
  let notBefore = 0;

  async function check(signal, deadline) {
    for (let attempt = 0; now() < deadline; attempt++) {
      const wait = Math.min(notBefore, deadline) - now();
      if (wait > 0) await sleep(wait, signal);
      signal.throwIfAborted();
      const remaining = deadline - now();
      if (remaining <= 0) break;
      let delay = 0;
      try {
        delay = await withAbort(probe(signal, Math.min(probeMs, remaining)), signal);
        if (delay === null) return;
      } catch (error) {
        signal.throwIfAborted();
        // Fetch exposes connection and cross-origin failures as TypeError.
        if (!(error instanceof TypeError) && error.name !== "AbortError") throw error;
      }
      notBefore = now() + Math.max(delay, RETRY_DELAYS[Math.min(attempt, RETRY_DELAYS.length - 1)]);
    }
    throw new BackendStartupError("timeout");
  }

  function start() {
    if (operation) return operation;
    const attempt = new AbortController();
    const deadline = now() + deadlineMs;
    const timer = setTimeout(() => attempt.abort(new BackendStartupError("timeout")), deadlineMs);
    controller = attempt;
    operation = check(attempt.signal, deadline).then(
      () => { if (controller === attempt) onState("ready"); },
      error => {
        if (controller === attempt) onState("failed", error);
        throw error;
      },
    ).finally(() => {
      clearTimeout(timer);
      if (controller === attempt) controller = undefined;
    });
    onState("checking");
    return operation;
  }

  function cancel() {
    if (!controller) return false;
    const attempt = controller;
    controller = undefined;
    operation = undefined;
    attempt.abort();
    return true;
  }

  function reset() {
    if (!controller) operation = undefined;
  }

  return { start, cancel, reset };
}
