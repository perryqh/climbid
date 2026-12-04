"use strict";

// The hero art crops tighter on narrow screens so the climber and the cliff stay large.
(function () {
  const svg = document.querySelector(".hero-art svg");
  if (!svg) return;
  const narrow = window.matchMedia("(max-width: 839px)");
  function fit() {
    svg.setAttribute("viewBox", narrow.matches ? "20 70 680 430" : "0 0 700 520");
  }
  fit();
  narrow.addEventListener("change", fit);
})();
