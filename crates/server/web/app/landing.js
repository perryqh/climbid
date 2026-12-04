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

// Two hero scenes; each visit gets one at random. ?hero=gym or ?hero=duo picks one.
(function () {
  const art = document.querySelector(".hero-art");
  if (!art) return;
  const asked = new URLSearchParams(location.search).get("hero");
  const duo = asked === "duo" || (asked !== "gym" && Math.random() < 0.5);
  art.classList.toggle("duo-scene", duo);
})();
