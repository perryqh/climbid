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

// How it works: the phone plays from the shutter each time it scrolls into
// view, and rests on the finished photo otherwise (and for reduced motion).
(function () {
  const body = document.querySelector(".how-body");
  if (!body || !("IntersectionObserver" in window)) return;
  const still = window.matchMedia("(prefers-reduced-motion: reduce)");
  new IntersectionObserver((seen) => {
    for (const e of seen) {
      if (e.isIntersecting && e.intersectionRatio >= 0.35) {
        if (!still.matches) body.classList.add("play");
      } else if (!e.isIntersecting) {
        body.classList.remove("play");
      }
    }
  }, { threshold: [0, 0.35] }).observe(body.querySelector(".phone") || body);
})();

// A staging copy says so here too (common.js does it on the app's pages), so
// it's never taken for the real ClimbID.
(async function () {
  let staging = false;
  try {
    const r = await fetch("/web/config", { credentials: "same-origin" });
    staging = r.ok && !!(await r.json()).staging;
  } catch (_) { return; }
  if (!staging) return;
  if (!document.title.startsWith("Staging")) document.title = `Staging · ${document.title}`;
  const logo = document.querySelector("header .logo");
  if (logo && !logo.querySelector(".staging-badge")) {
    logo.append(Object.assign(document.createElement("span"), { className: "staging-badge", textContent: "Staging" }));
  }
})();
