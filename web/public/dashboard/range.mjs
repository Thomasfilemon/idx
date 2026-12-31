// The standalone explorer uses text buttons; the legacy dashboard keeps its select.
export function createRangeControl(element) {
  if (!element.querySelectorAll || !element.matches?.(".range-selector")) {
    return {
      get: () => element.value,
      set: value => { element.value = value; },
      bind: callback => element.addEventListener("change", callback),
      focus: () => element.focus(),
    };
  }
  const buttons = [...element.querySelectorAll("button[data-range]")];
  const get = () => buttons.find(button => button.getAttribute("aria-pressed") === "true").dataset.range;
  const set = value => {
    if (!buttons.some(button => button.dataset.range === value)) return;
    for (const button of buttons) button.setAttribute("aria-pressed", String(button.dataset.range === value));
  };
  const listeners = [];
  for (const button of buttons) button.addEventListener("click", () => {
    if (get() === button.dataset.range) return;
    set(button.dataset.range);
    for (const callback of listeners) callback();
  });
  return { get, set, bind: callback => listeners.push(callback),
    focus: () => buttons.find(button => button.dataset.range === get()).focus() };
}
