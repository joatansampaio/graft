(() => {
  let height = 0;
  let viewport = innerHeight;
  const report = () => {
    const body = document.body;
    if (!body) return;
    const style = getComputedStyle(body);
    const margins =
      (parseFloat(style.marginTop) || 0) +
      (parseFloat(style.marginBottom) || 0);
    const next = Math.ceil(
      Math.max(body.getBoundingClientRect().height, body.scrollHeight) +
        margins,
    );
    const grown = innerHeight - viewport;
    // Content that follows the window's height would make the window grow without end.
    const followsWindow = grown !== 0 && next - height === grown;
    viewport = innerHeight;
    if (next === height) return;
    height = next;
    if (!followsWindow) console.debug("graft-content-height:" + next);
  };
  addEventListener("DOMContentLoaded", () => {
    new ResizeObserver(report).observe(document.body);
    report();
  });
  addEventListener("load", report);
  addEventListener("resize", report);
})();
