export function createFormatting() {
  let fmt;
  let dateFmt, percentFmt;
  function setLocale(locale) {
    fmt = new Intl.NumberFormat(locale, { maximumFractionDigits: 2 });
    percentFmt = new Intl.NumberFormat(locale, { minimumFractionDigits: 2, maximumFractionDigits: 2, signDisplay: "exceptZero" });
    dateFmt = new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeStyle: "short", timeZone: "Asia/Jakarta" });
  }
  setLocale("id-ID");
  const number = (n) => Number.isFinite(n) ? fmt.format(n) : "—";
  const money = (n) => Number.isFinite(n) ? "Rp" + fmt.format(n) : "—";
  const signed = (n, unit = "") => Number.isFinite(n) ? (n > 0 ? "+" : "") + fmt.format(n) + unit : "—";
  const signedPercent = n => Number.isFinite(n) ? percentFmt.format(n) + "%" : "—";
  const cls = (n) => n > 0 ? "positive" : n < 0 ? "negative" : "";
  const date = (value) => { if (!value) return "—"; const d = new Date(value); return Number.isNaN(d.getTime()) ? "—" : dateFmt.format(d) + " WIB"; };
  function quoteChange(change, percent) {
    if (!Number.isFinite(change)) return signed(percent, "%");
    return Number.isFinite(percent) ? signed(change) + " (" + signed(percent, "%") + ")" : signed(change);
  }
  return { setLocale, number, money, signed, signedPercent, cls, date, quoteChange };
}
