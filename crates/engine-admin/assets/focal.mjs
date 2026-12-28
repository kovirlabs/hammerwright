// The focal point of a picture (templates/admin/media_item.html): a tap or
// click on the picture fills in the two number fields and moves the mark.
// The fields work without this script and from the keyboard. Listens on the
// document, so it goes on working when htmx swaps the page.
const parts = (el) => {
  const box = el.closest?.("[data-focal]");
  return box && {
    img: box.querySelector("img"),
    mark: box.querySelector("[data-focal-mark]"),
    x: document.getElementById("focal_x"),
    y: document.getElementById("focal_y"),
  };
};

const draw = ({ mark, x, y }) => {
  const at = (field) => (field.value === "" ? 50 : Math.min(100, Math.max(0, Number(field.value) || 0)));
  mark.setAttribute("x", `${at(x)}%`);
  mark.setAttribute("y", `${at(y)}%`);
};

document.addEventListener("click", (e) => {
  const p = parts(e.target);
  if (!p) return;
  const r = p.img.getBoundingClientRect();
  if (!r.width || !r.height) return;
  const percent = (v, size) => Math.min(100, Math.max(0, Math.round((v / size) * 100)));
  p.x.value = percent(e.clientX - r.left, r.width);
  p.y.value = percent(e.clientY - r.top, r.height);
  draw(p);
});

document.addEventListener("input", (e) => {
  if (e.target.id !== "focal_x" && e.target.id !== "focal_y") return;
  const box = document.querySelector("[data-focal]");
  if (box) draw(parts(box));
});
