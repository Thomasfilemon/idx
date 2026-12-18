# Phase 4.2 release candidate

The private Screener preview exposes IDR price and daily change from the snapshot's session. Supplementary valuation, yield and average-volume filters and sorting remain unavailable. Market, quote and history keep existing REST schema identifiers. Market adds serving bounds and benchmark time. CLI and MCP keep their provider fallback.

The REST board attempts Yahoo rich batches, backfills only unresolved symbols when fallback is eligible and requests IHSG independently. MSN bulk needs matched-session parity for the entire universe, including volume, corporate actions and market-state behavior, and verified usage permissions. It is not in the REST snapshot path.

## Review gates

- Require applicable CI and Nix checks and the exact staged Git tree. Review the preview coverage and failure tests, including recorded active-market evidence.
- Verify public data rights for display, storage and redistribution through the API. Technical endpoint availability does not establish these rights.
- Retain draft status until release gates pass. Obtain explicit approval before changing production.

## Deployment and rollback

1. Record the current Render deploy, Pages deployment and Git heads. At preparation, production API is commit 3234ec9e57f3479031a4cbc186443e2e87b6c35f, Render deploy dep-dchj023l550s73ferqkg.
2. After approval and successful gates, use the reviewed PR and verify the resulting main tree. Keep the preview digest unset on production. Only main can publish the production Pages site.
3. Verify the exact live Render commit and health. Confirm Market Overview, IHSG, breadth, gainers, losers, coverage, snapshot status and expiry. Check BBCA and its 3-month history with indicators, and an earlier history cursor.
4. Smoke-test stock search, watchlist, historical charts and pagination, bilingual controls and responsive layouts. Unauthenticated Screener must return HTTP 404.
5. On blocking regressions, restore the prior Render deploy targeting 3234ec9 and revert the precise Pages release on main. Rerun the Pages workflow on the restored tree and retest Market, quote, history and health. Preserve review and rollback history.
