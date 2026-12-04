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

// The climbers. Each is one jointed figure: keyframes say where the hips,
// hands and feet go, and every frame the arms and legs are solved from those
// points, so a hand on a hold stays on the hold while the body moves under it.
// The clock is the CSS loop's own, so the people stay in step with the lines.
(function () {
  const art = document.querySelector(".hero-art");
  const layer = art && art.querySelector(".climbers");
  if (!layer) return;
  const NS = "http://www.w3.org/2000/svg";
  const LOOP = 20;
  const duo = art.classList.contains("duo-scene");

  // ---- small vector helpers ----
  const lerp = (a, b, u) => a + (b - a) * u;
  const mix = (a, b, u) => [lerp(a[0], b[0], u), lerp(a[1], b[1], u)];
  const add = (a, b) => [a[0] + b[0], a[1] + b[1]];
  const sub = (a, b) => [a[0] - b[0], a[1] - b[1]];
  const mul = (a, k) => [a[0] * k, a[1] * k];
  const len = (a) => Math.hypot(a[0], a[1]);
  const clamp = (x, lo, hi) => Math.max(lo, Math.min(hi, x));
  const ease = (u) => u * u * (3 - 2 * u);
  const rot = (v, a) => [v[0] * Math.cos(a) - v[1] * Math.sin(a), v[0] * Math.sin(a) + v[1] * Math.cos(a)];
  const f1 = (x) => (Math.round(x * 10) / 10).toString();
  const pt = (p) => f1(p[0]) + " " + f1(p[1]);

  // Two-bone reach: the elbow or knee bulges toward `bend`.
  function reach(root, target, l1, l2, bend) {
    const d0 = sub(target, root);
    const d = clamp(len(d0), Math.abs(l1 - l2) + 0.01, l1 + l2 - 0.01);
    const a0 = Math.atan2(d0[1], d0[0]);
    const a = Math.acos(clamp((l1 * l1 + d * d - l2 * l2) / (2 * l1 * d), -1, 1));
    const end = add(root, [Math.cos(a0) * d, Math.sin(a0) * d]);
    const j1 = add(root, [Math.cos(a0 + a) * l1, Math.sin(a0 + a) * l1]);
    const j2 = add(root, [Math.cos(a0 - a) * l1, Math.sin(a0 - a) * l1]);
    const mid = mix(root, end, 0.5);
    const s1 = (j1[0] - mid[0]) * bend[0] + (j1[1] - mid[1]) * bend[1];
    const s2 = (j2[0] - mid[0]) * bend[0] + (j2[1] - mid[1]) * bend[1];
    return [s1 >= s2 ? j1 : j2, end];
  }

  // ---- bodies (units: a standing figure is about 150 tall at scale 1) ----
  const BODY = { T: 42, head: 22, headBack: 16, sw: 14, hw: 5, ua: 28, fa: 26, th: 39, sh: 37 };
  const LOOKS = {
    man: { skin: "#d6a07a", legs: "#c08a64", top: "#c24e2f", seam: "#9a3a20", bottom: "#3a3632", shorts: true,
      hair: "#3a2a22", st: 19, ww: 8, arm: 7.5, fore: 6.5, bicep: 4.6, hand: 3.6 },
    ana: { skin: "#d6a07a", legs: "#3a3632", top: "#2f6690", seam: "#22496a", bottom: "#3a3632", shorts: false,
      hair: "#3a2a22", st: 14, ww: 7, arm: 6.5, fore: 6, bicep: 0, hand: 3.3, tail: true, sw: 10 },
    bea: { skin: "#8d5a3b", legs: "#2a3a4a", top: "#d9893a", seam: "#a8641f", bottom: "#2a3a4a", shorts: false,
      hair: "#7a3420", st: 14, ww: 7, arm: 6.5, fore: 6, bicep: 0, hand: 3.3, bun: true, sw: 10 },
  };

  function line(a, b, c, color, w) {
    return '<path d="M' + pt(a) + "L" + pt(b) + "L" + pt(c) + '" fill="none" stroke="' + color +
      '" stroke-width="' + f1(w) + '" stroke-linecap="round" stroke-linejoin="round"/>';
  }
  function circle(c, r, fill, extra) {
    return '<circle cx="' + f1(c[0]) + '" cy="' + f1(c[1]) + '" r="' + f1(r) + '" fill="' + fill + '"' + (extra || "") + "/>";
  }

  // Lay out the joints of a pose. `st` holds world points and the scale.
  function joints(st, lk) {
    const k = st.s;
    const sw = (lk.sw || BODY.sw) * k;
    const P = st.P;
    let lean = st.lean || 0;
    if (st.mode === "back" && st.autoLean !== false) {
      const hm = mix(st.H[0], st.H[1], 0.5);
      lean += clamp(Math.atan2(hm[0] - P[0], P[1] - hm[1]) * 0.55, -0.4, 0.4);
    }
    const up = rot([0, -1], lean);
    const across = rot([1, 0], lean);
    const neck = add(P, mul(up, BODY.T * k));
    const sh = [add(neck, mul(across, -sw)), add(neck, mul(across, sw))];
    const hip = [add(P, [-BODY.hw * k, 0]), add(P, [BODY.hw * k, 0])];
    const head = add(neck, mul(rot(up, st.nod || 0), (st.mode === "back" && !st.walk ? BODY.headBack : BODY.head) * k));
    return { k, P, lean, up, neck, sh, hip, head };
  }

  // Keep hands and feet that hold the rock within reach: move the hips, not the holds.
  function settle(st, lk) {
    if (!st.hang) return st;
    const k = st.s;
    const arm = (BODY.ua + BODY.fa) * k * 0.985;
    const leg = (BODY.th + BODY.sh) * k * 0.97;
    let P = st.P.slice();
    for (let n = 0; n < 10; n++) {
      const j = joints(Object.assign({}, st, { P }), lk);
      for (let i = 0; i < 2; i++) {
        if (!st.fOn[i]) continue;
        const d = sub(st.F[i], j.hip[i]);
        const over = len(d) - leg;
        if (over > 0) P = add(P, mul(d, over / len(d)));
      }
      const j2 = joints(Object.assign({}, st, { P }), lk);
      for (let i = 0; i < 2; i++) {
        if (!st.hOn[i]) continue;
        const d = sub(st.H[i], j2.sh[i]);
        const over = len(d) - arm;
        if (over > 0) P = add(P, mul(d, over / len(d)));
      }
    }
    return Object.assign({}, st, { P });
  }

  function figure(st, lk) {
    const j = joints(st, lk);
    const k = j.k;
    const out = [];
    const front = st.mode === "front";
    const armBend = st.armBend || (front ? [[-1, 0.4], [1, 0.4]] : [[-1, 0.7], [1, 0.7]]);
    const legBend = st.legBend || (front ? [[1, -0.2], [1, -0.2]] : [[-1, -0.25], [1, -0.25]]);
    const arms = [0, 1].map((i) => {
      const [el, hand] = reach(j.sh[i], st.H[i], BODY.ua * k, BODY.fa * k, armBend[i]);
      return { sh: j.sh[i], el, hand };
    });
    const legs = [0, 1].map((i) => {
      const [kn, foot] = reach(j.hip[i], st.F[i], BODY.th * k, BODY.sh * k, legBend[i]);
      return { hip: j.hip[i], kn, foot };
    });
    const drawArm = (a, i) => {
      out.push(line(a.sh, a.el, a.el, lk.skin, lk.arm * k));
      out.push(line(a.el, a.el, a.hand, lk.skin, lk.fore * k));
      const flex = st.flex && st.flex[i];
      if (lk.bicep) out.push(circle(mix(a.sh, a.el, 0.55), (lk.bicep + (flex ? 1.6 : 0)) * k, lk.skin));
      out.push(circle(a.hand, lk.hand * k * (st.fist && st.fist[i] ? 1.15 : 1), lk.skin));
      if (st.prop === "phone" && i === 1) {
        out.push('<g transform="translate(' + pt(add(a.hand, [-8 * k, -16 * k])) + ") rotate(-8) scale(" + f1(k) +
          ')"><rect width="14" height="24" rx="3" fill="#1c1915"/><rect x="1.6" y="2" width="10.8" height="17" rx="1.5" fill="#d7e4ed" opacity="' +
          f1(st.glow || 0) + '"/></g>');
      }
      if (st.prop === "point" && i === 1) {
        const dir = sub(a.hand, a.el);
        out.push(line(a.hand, a.hand, add(a.hand, mul(dir, 7 * k / len(dir))), lk.skin, 3 * k));
      }
    };
    const drawLeg = (l, i) => {
      out.push(line(l.hip, l.kn, l.foot, lk.legs, (lk.shorts ? 6.5 : 8.5) * k));
      if (lk.shorts) out.push(line(l.hip, mix(l.hip, l.kn, 0.6), mix(l.hip, l.kn, 0.6), lk.bottom, 10.5 * k));
      if (front || st.walk) {
        const toe = front ? 4 : 0;
        out.push('<ellipse cx="' + f1(l.foot[0] + toe * k) + '" cy="' + f1(l.foot[1] + 1 * k) + '" rx="' + f1((front ? 9.5 : 6) * k) +
          '" ry="' + f1(4.3 * k) + '" fill="#2a2420"/>');
      } else {
        out.push('<ellipse cx="' + f1(l.foot[0]) + '" cy="' + f1(l.foot[1] + 1.5 * k) + '" rx="' + f1(5.5 * k) + '" ry="' + f1(6.5 * k) +
          '" fill="#2a2420"/>');
      }
    };
    const torso = () => {
      const T = BODY.T;
      const s = lk.st;
      const w = lk.ww;
      const d = "M" + -w + " 4C" + (-w - 3) + " " + f1(-0.35 * T) + " " + -s + " " + f1(-0.6 * T) + " " + -s + " " + (-T + 4) +
        "c0-6 5-10 12-10h" + (2 * s - 24) + "c7 0 12 4 12 10C" + s + " " + f1(-0.6 * T) + " " + (w + 3) + " " + f1(-0.35 * T) + " " + w + " 4z";
      let g = '<g transform="translate(' + pt(j.P) + ") rotate(" + f1((j.lean * 180) / Math.PI) + ") scale(" + f1(k) + ')">';
      g += '<path d="' + d + '" fill="' + lk.top + '"/>';
      g += front
        ? '<path d="M' + (-s + 6) + " " + (-T + 6) + 'c5 6 5 16 2 24" fill="none" stroke="' + lk.seam + '" stroke-width="2" opacity="0.5"/>'
        : '<path d="M' + (-s + 4) + " " + (-T + 6) + "c4 8 8 16 9 " + (T - 12) + "M" + (s - 4) + " " + (-T + 6) + "c-4 8-8 16-9 " + (T - 12) +
          '" fill="none" stroke="' + lk.seam + '" stroke-width="2" opacity="0.45"/>';
      g += '<path d="M' + (-w - 4) + " 0h" + (2 * w + 8) + '" stroke="#1c1915" stroke-width="4.6" stroke-linecap="round" opacity="0.85"/>';
      g += front ? '<rect x="' + (-w - 8) + '" y="-6" width="8.5" height="10" rx="3" fill="#e8c4a0"/>'
        : '<rect x="-5" y="-5" width="10" height="11" rx="3" fill="#e8c4a0"/>';
      return g + "</g>";
    };
    const head = () => {
      const h = j.head;
      let g = "";
      g += line(j.neck, mix(j.neck, h, 0.55), mix(j.neck, h, 0.55), lk.skin, 7.5 * k);
      if (lk.bun) g += circle(add(h, mul([-5, -12], k)), 6.5 * k, lk.hair);
      if (front) {
        if (lk.tail) g += '<path transform="translate(' + pt(h) + ") scale(" + f1(k) + ')" d="M-10 -9c-12 0-16 8-14 18 2 7 6 11 3 18" fill="none" stroke="' + lk.hair + '" stroke-width="6.5" stroke-linecap="round"/>';
        g += circle(h, 13 * k, lk.skin);
        g += '<g transform="translate(' + pt(h) + ") scale(" + f1(k) + ')">';
        g += '<path d="M-13 1c-1-10 5-16 13-16 7 0 12 3 13 9-6-3-13-3-19 0-3 2-5 4-7 7z" fill="' + lk.hair + '"/>';
        g += '<circle cx="7" cy="-1.5" r="1.8" fill="#1c1915"/>';
        if (st.face === "grin") g += '<path d="M4 5c2.5 3.4 7 3.4 9 0z" fill="#fffaf6" stroke="#1c1915" stroke-width="1.2" stroke-linejoin="round"/>';
        else if (st.face === "set") g += '<path d="M5 6h7" stroke="#1c1915" stroke-width="1.4" stroke-linecap="round"/><path d="M3.5 -6.5l7 1.6" stroke="#1c1915" stroke-width="1.6" stroke-linecap="round"/>';
        else g += '<path d="M5 5.5c2 1.6 5 1.6 7 0" fill="none" stroke="#1c1915" stroke-width="1.3" stroke-linecap="round"/>';
        g += '<circle cx="-3" cy="2" r="2.6" fill="#1c1915" opacity="0.08"/></g>';
      } else {
        if (!lk.bun && !lk.tail) g += circle(add(h, [-12.5 * k, 1 * k]), 3.3 * k, lk.skin) + circle(add(h, [12.5 * k, 1 * k]), 3.3 * k, lk.skin);
        g += circle(h, 12.8 * k, lk.hair);
        if (lk.tail) g += '<path transform="translate(' + pt(h) + ") scale(" + f1(k) + ')" d="M0 -4c-1 8 5 13 3 24" fill="none" stroke="' + lk.hair + '" stroke-width="6.5" stroke-linecap="round"/>';
        if (!lk.bun && !lk.tail) g += '<path transform="translate(' + pt(h) + ") scale(" + f1(k) + ')" d="M-10 9c6 3 14 3 20 0" fill="none" stroke="' + lk.skin + '" stroke-width="3" stroke-linecap="round"/>';
      }
      return g;
    };
    if (front) {
      drawArm(arms[0], 0);
      legs.forEach(drawLeg);
      out.push(torso());
      out.push(head());
      drawArm(arms[1], 1);
    } else {
      legs.forEach(drawLeg);
      out.push(torso());
      out.push(head());
      drawArm(arms[0], 0);
      drawArm(arms[1], 1);
    }
    return { svg: out.join(""), j, arms, legs };
  }

  // ---- keyframes ----
  // A track is a list of states with times. Between two states every point
  // eases across; a hand or foot that changes holds lifts off the rock on the way.
  function Track(first) {
    this.keys = [Object.assign({ t: 0, op: 1 }, first)];
  }
  Track.prototype.last = function () { return this.keys[this.keys.length - 1]; };
  Track.prototype.to = function (dt, patch) {
    const prev = this.last();
    const k = Object.assign({}, prev, { fx: null, puff: null, say: null, linear: false }, patch, { t: prev.t + dt });
    this.keys.push(k);
    return this;
  };
  Track.prototype.hold = function (dt) { return this.to(dt, {}); };
  Track.prototype.at = function (t) {
    const ks = this.keys;
    if (t <= ks[0].t) return ks[0];
    for (let i = 1; i < ks.length; i++) {
      const b = ks[i];
      if (t <= b.t) {
        const a = ks[i - 1];
        const u = (t - a.t) / Math.max(1e-6, b.t - a.t);
        const e = b.linear ? u : ease(u);
        const st = Object.assign({}, a, {
          s: lerp(a.s, b.s, e), P: mix(a.P, b.P, e), lean: lerp(a.lean || 0, b.lean || 0, e),
          op: lerp(a.op, b.op, e), glow: lerp(a.glow || 0, b.glow || 0, e), nod: lerp(a.nod || 0, b.nod || 0, e),
          fx: b.fx, fxu: u, puff: b.puff, say: b.say, flex: b.flex || a.flex,
          wall: lerp(a.wall || 0, b.wall || 0, e),
        });
        const arc = Math.sin(Math.PI * u);
        st.H = [0, 1].map((i) => {
          const p = mix(a.H[i], b.H[i], e);
          const moving = len(sub(a.H[i], b.H[i])) > 1;
          return moving && b.hang ? add(p, [(i ? 1 : -1) * 4 * a.s * arc, 0]) : p;
        });
        st.F = [0, 1].map((i) => {
          const p = mix(a.F[i], b.F[i], e);
          const moving = len(sub(a.F[i], b.F[i])) > 1;
          if (!moving) return p;
          if (b.hang) return add(p, [(i ? 1 : -1) * 7 * a.s * arc, 0]);
          if (b.walk) return add(p, [0, -6 * a.s * arc]);
          return p;
        });
        st.hOn = [0, 1].map((i) => a.hOn[i] && b.hOn[i] && len(sub(a.H[i], b.H[i])) <= 1);
        st.fOn = [0, 1].map((i) => a.fOn[i] && b.fOn[i] && len(sub(a.F[i], b.F[i])) <= 1);
        st.hang = a.hang && b.hang;
        return st;
      }
    }
    return ks[ks.length - 1];
  };

  // Ground poses, in body units from the point between the feet.
  function onGround(B, s, pose) {
    const w = (v) => add(B, mul(v, s));
    return {
      mode: "front", s, P: w(pose.P), H: pose.H.map(w), F: pose.F.map(w), lean: pose.lean || 0,
      hang: false, walk: false, hOn: [0, 0], fOn: [0, 0], armBend: pose.armBend || null, legBend: pose.legBend || null,
      prop: pose.prop || null, face: pose.face || null, flex: pose.flex || null, fist: pose.fist || null, nod: 0,
    };
  }
  const POSE = {
    idle: { P: [0, -74], F: [[-8, 0], [15, 0]], H: [[-9, -71], [15, -70]], armBend: [[-1, 0], [1, 0]] },
    photo: { P: [0, -74], F: [[-10, 0], [13, 0]], H: [[27, -138], [36, -136]], armBend: [[0, 1], [0.3, 1]], prop: "phone" },
    point: { P: [0, -74], F: [[-6, 0], [19, 0]], H: [[-8, -72], [52, -152]], armBend: [[-1, 0], [0, 1]], prop: "point" },
    flexLo: { P: [0, -73], F: [[-12, 0], [20, 0]], H: [[-32, -132], [36, -130]], armBend: [[-1, 0.5], [1, 0.5]], face: "set" },
    flexHi: { P: [0, -75], F: [[-13, 0], [21, 0]], H: [[-30, -150], [34, -148]], armBend: [[-1, 0.2], [1, 0.2]], face: "grin", flex: [1, 1] },
    chalk: { P: [-2, -73], F: [[-10, 0], [16, 0]], H: [[-15, -70], [-4, -76]], armBend: [[-1, 0], [1, 0.6]] },
    chalk2: { P: [-2, -73], F: [[-10, 0], [16, 0]], H: [[-1, -77], [-6, -74]], armBend: [[-1, 0.5], [1, 0.6]] },
    watch: { P: [0, -74], F: [[-6, 0], [18, 0]], H: [[-6, -72], [20, -140]], armBend: [[-1, 0], [1, 0.3]] },
    ready: { P: [-3, -64], F: [[-14, 0], [22, 0]], H: [[-20, -84], [28, -86]], armBend: [[-1, 0.6], [1, 0.6]], legBend: [[1, -0.2], [1, -0.2]], lean: 0.18, face: "set" },
    readyHi: { P: [-3, -67], F: [[-14, 0], [22, 0]], H: [[-20, -88], [28, -90]], armBend: [[-1, 0.6], [1, 0.6]], lean: 0.15, face: "set" },
  };

  // Walk (or run) from the current spot to B, turning to face the rock.
  function walkTo(tr, B, s1, steps, dur, run) {
    const a = tr.last();
    const B0 = mix(a.F[0], a.F[1], 0.5);
    const s0 = a.s;
    const dt = dur / (steps + 1);
    for (let i = 1; i <= steps + 1; i++) {
      const u = Math.min(1, i / steps);
      const c = mix(B0, B, u);
      const s = lerp(s0, s1, u);
      const prev = tr.last();
      const F = prev.F.slice();
      const m = (i - 1) % 2;
      F[m] = add(c, [(m ? 7 : -7) * s, i > steps ? 0 : 0]);
      if (i > steps) F[1 - m] = add(c, [(m ? -7 : 7) * s, 0]);
      const bob = run ? 8 : 3;
      const swing = m ? 1 : -1;
      tr.to(dt, {
        mode: "back", walk: true, hang: false, s, linear: i <= steps,
        P: add(c, [0, (-72 + (i > steps ? 2 : bob)) * s]), F,
        H: [add(c, [-17 * s, (run ? -64 : -32 - 6 * swing) * s]), add(c, [17 * s, (run ? -64 : -32 + 6 * swing) * s])],
        armBend: run ? [[-1, 1], [1, 1]] : [[-1, 0], [1, 0]], legBend: [[-1, 0.3], [1, 0.3]], lean: run ? 0.0 : 0,
        prop: null, face: null, flex: null, fist: null, autoLean: false,
      });
    }
  }

  // ---- routes: where the crack or seam runs at each height ----
  function bez(p0, p1, p2, p3, u) {
    const v = 1 - u;
    return [
      v * v * v * p0[0] + 3 * v * v * u * p1[0] + 3 * v * u * u * p2[0] + u * u * u * p3[0],
      v * v * v * p0[1] + 3 * v * v * u * p1[1] + 3 * v * u * u * p2[1] + u * u * u * p3[1],
    ];
  }
  function sampled(segs) {
    const pts = [];
    segs.forEach((c) => { for (let i = 0; i <= 40; i++) pts.push(bez(c[0], c[1], c[2], c[3], i / 40)); });
    pts.sort((p, q) => p[1] - q[1]);
    return (y) => {
      for (let i = 1; i < pts.length; i++) {
        if (pts[i][1] >= y) {
          const a = pts[i - 1], b = pts[i];
          return lerp(a[0], b[0], (y - a[1]) / Math.max(1e-6, b[1] - a[1]));
        }
      }
      return pts[pts.length - 1][0];
    };
  }
  // Birch Tree Crack and The Stretcher, the same curves the route lines draw.
  const CRACK = sampled([
    [[381, 399], [372.5, 367.3], [330.3, 264], [330, 209]],
    [[330, 209], [329.7, 154], [370.8, 92.3], [379, 69]],
  ]);
  const SEAM = (y) => lerp(417, 435, (414 - y) / (414 - 96));
  // The tops of the two lines: where a climber has finished.
  const LIP = (x) => (x <= 379 ? 69 : lerp(69, 96, Math.min(1, (x - 379) / 56)));

  // Climb from standing at the foot of the route to both hands on the lip.
  // One cycle: hang on straight arms, step one foot up and shift onto it, bring
  // the other foot up, stand up with the hips in, reach, then match the other hand.
  function climb(tr, route, opts) {
    const s = tr.last().s;
    const k = s;
    const side = (i) => (i ? 1 : -1);
    const st = () => tr.last();
    const lipAt = (x) => LIP(x) + 2;
    const handAt = (y, i) => [route(y) + side(i) * 8 * k, y];
    const footAt = (y, i) => [route(y) + side(i) * (opts.footSpread || 17) * k, y];
    const base = { mode: "back", walk: false, hang: true, autoLean: true, armBend: null, legBend: null, lean: 0 };
    // first reach from the ground
    const g = st();
    const gy = mix(g.F[0], g.F[1], 0.5)[1];
    const h1 = handAt(g.P[1] - 92 * k, 1);
    tr.to(0.22, Object.assign({}, base, { hang: false, H: [g.H[0], h1], hOn: [0, 1], fOn: [1, 1] }));
    tr.to(0.2, { H: [handAt(g.P[1] - 80 * k, 0), h1], hOn: [1, 1] });
    tr.to(0.1, { hang: true });
    let lead = 0;
    let cycles = 0;
    const plan = opts.plan || (() => "");
    for (;;) {
      cycles++;
      const c = st();
      const handsY = Math.max(c.H[0][1], c.H[1][1]);
      const ev = plan(cycles, handsY);
      const lowFoot = Math.max(c.F[0][1], c.F[1][1]);
      const f = 1 - lead; // step the foot opposite the hand that will reach
      // a. straight arms, hips over the foot that stays
      const hangY = Math.min(handsY + 86 * k, lowFoot - 24 * k);
      tr.to(0.16, { P: [lerp(route(hangY), c.F[1 - f][0], 0.35), hangY] });
      if (ev === "slip") {
        // the foot skates off; she swings on straight arms and gets her feet back
        const hm = mix(c.H[0], c.H[1], 0.5);
        const drop = [hm[0], hm[1] + 92 * k];
        tr.to(0.12, { F: [add(c.F[0], [-4 * k, 10 * k]), add(c.F[1], [6 * k, 12 * k])], fOn: [0, 0], P: add(drop, [6 * k, -8 * k]), say: "!", wall: 1 });
        tr.to(0.22, { F: [add(drop, [-9 * k, 66 * k]), add(drop, [13 * k, 64 * k])], P: add(drop, [-7 * k, 0]), say: "!", wall: 1.5 });
        tr.to(0.22, { F: [add(drop, [8 * k, 64 * k]), add(drop, [20 * k, 60 * k])], P: add(drop, [5 * k, 0]), wall: 1 });
        tr.to(0.18, { F: [add(drop, [-4 * k, 66 * k]), add(drop, [9 * k, 64 * k])], P: add(drop, [-2 * k, 0]), wall: 0.4 });
        const fy = drop[1] + 34 * k;
        tr.to(0.22, { F: [footAt(fy + 6 * k, 0), add(drop, [9 * k, 64 * k])], fOn: [1, 0], wall: 0 });
        tr.to(0.22, { F: [footAt(fy + 6 * k, 0), footAt(fy, 1)], fOn: [1, 1], P: [route(fy - 30 * k), fy - 30 * k] });
        continue;
      }
      if (ev === "dyno") {
        tr.dynoAt = tr.keys.length - 1;
        // sink, drive with the legs, both hands fly to a hold far above, feet swing off and back
        const fy = hangY + 26 * k;
        tr.to(0.2, { F: [footAt(fy + 4 * k, 0), c.F[1]], fOn: [1, 1] });
        tr.to(0.2, { F: [footAt(fy + 4 * k, 0), footAt(fy, 1)] });
        const sink = [route(hangY), hangY + 6 * k];
        tr.to(0.22, { P: sink, lean: 0 });
        const top = Math.max(lipAt(route(0)) + 20 * k, handsY - 78 * k);
        const target = [handAt(top, 0), handAt(top + 4 * k, 1)];
        const fly = [route(top + 40 * k), top + 70 * k];
        tr.to(0.16, { P: fly, H: [mix(c.H[0], target[0], 0.75), mix(c.H[1], target[1], 0.75)], hOn: [0, 0], wall: 2.2, linear: true });
        tr.to(0.1, { P: [fly[0], top + 66 * k], H: target, hOn: [0, 0], fOn: [0, 0], wall: 2.5, linear: true,
          F: [add(fly, [-8 * k, 60 * k]), add(fly, [10 * k, 58 * k])] });
        const hang = [route(top), top + 92 * k];
        tr.to(0.2, { P: add(hang, [9 * k, 0]), hOn: [1, 1], F: [add(hang, [0, 70 * k]), add(hang, [22 * k, 62 * k])], wall: 1.2, fx: "catch" });
        tr.to(0.22, { P: add(hang, [-6 * k, 0]), F: [add(hang, [-16 * k, 64 * k]), add(hang, [2 * k, 68 * k])], wall: 0.5 });
        tr.to(0.2, { P: add(hang, [2 * k, 0]), F: [add(hang, [-6 * k, 68 * k]), add(hang, [8 * k, 68 * k])], wall: 0 });
        const ny = hang[1] + 48 * k;
        tr.to(0.22, { F: [footAt(ny, 0), add(hang, [8 * k, 68 * k])], fOn: [1, 0] });
        tr.to(0.22, { F: [footAt(ny, 0), footAt(ny - 8 * k, 1)], fOn: [1, 1] });
        lead = 1 - lead;
        continue;
      }
      // b. high step with foot f, c. weight onto it, d. the other foot follows
      const fy = Math.min(c.F[f][1] - 8 * k, hangY + 30 * k);
      const F = c.F.slice();
      F[f] = footAt(fy, f);
      tr.to(0.2, { F: F.slice() });
      tr.to(0.12, { P: [lerp(route(hangY), F[f][0], 0.45), hangY - 4 * k] });
      F[1 - f] = footAt(Math.min(c.F[1 - f][1] - 8 * k, fy + 10 * k), 1 - f);
      tr.to(0.2, { F: F.slice() });
      // e. stand up on the feet, hips in, arms bend
      const standY = Math.max(F[0][1], F[1][1]) - 66 * k;
      tr.to(0.18, { P: [route(standY), standY] });
      // f. reach with the lead hand; g. bring the other up
      const lipY = lipAt(route(standY - 90 * k));
      let ry = Math.max(standY - BODY.T * k - 44 * k, lipY);
      const H = c.H.slice();
      H[lead] = handAt(ry, lead);
      if (ry <= lipY + 0.5) H[lead] = [route(lipY) + side(lead) * 9 * k, lipAt(route(lipY) + side(lead) * 9 * k)];
      tr.to(0.2, { H: H.slice() });
      const oy = Math.max(ry + 14 * k, lipY);
      H[1 - lead] = handAt(oy, 1 - lead);
      const done = ry <= lipY + 0.5;
      if (done) H[1 - lead] = [route(lipY) + side(1 - lead) * 9 * k, lipAt(route(lipY) + side(1 - lead) * 9 * k)];
      tr.to(0.18, { H: H.slice() });
      lead = 1 - lead;
      if (done || cycles > 30) break;
    }
    // settle onto straight arms below the lip
    const c = st();
    const hy = Math.max(c.H[0][1], c.H[1][1]);
    const hx = mix(c.H[0], c.H[1], 0.5)[0];
    const py = hy + 78 * k;
    tr.to(0.25, { P: [hx, py] });
    tr.to(0.2, { F: [footAt(py + 52 * k, 0), c.F[1]] });
    tr.to(0.2, { F: [footAt(py + 52 * k, 0), footAt(py + 46 * k, 1)] });
  }

  // Squeeze or stretch the keys after `from` so the last one lands at `end`.
  function fit(tr, from, end) {
    const ks = tr.keys;
    const t0 = ks[from].t;
    const scale = (end - t0) / (ks[ks.length - 1].t - t0);
    for (let i = from + 1; i < ks.length; i++) ks[i].t = t0 + (ks[i].t - t0) * scale;
  }

  // ---- the two scenes ----
  const GYM_B = [176, 458];
  function gymTrack() {
    const tr = new Track(onGround(GYM_B, 1, POSE.idle));
    const g = (p, extra) => Object.assign(onGround(GYM_B, 1, p), extra || {});
    tr.to(1.2, g(POSE.idle));
    tr.to(0.35, g(POSE.photo, { glow: 0.9 }));
    tr.to(3.9, g(POSE.photo, { glow: 0.9 }));
    tr.to(0.35, g(POSE.point));
    tr.to(1.15, g(POSE.point));
    // a flex, twice, then once more to be sure
    tr.to(0.3, g(POSE.flexLo));
    tr.to(0.22, g(POSE.flexHi));
    tr.to(0.16, g(POSE.flexLo));
    tr.to(0.22, g(POSE.flexHi));
    tr.to(0.12, g(POSE.flexHi));
    // chalk up
    tr.to(0.22, g(POSE.chalk));
    tr.to(0.18, g(POSE.chalk2, { puff: 1 }));
    tr.to(0.12, g(POSE.chalk2, { puff: 1 }));
    // walk to the foot of Birch Tree Crack
    walkTo(tr, [CRACK(430) + 2, 432], 0.66, 4, 1.25, false);
    const from = tr.keys.length - 1;
    climb(tr, CRACK, {});
    fit(tr, from, 16.3);
    // on the lip: let go with one hand, punch the sky, flex
    const c = tr.last();
    const k = c.s;
    const j = joints(c, LOOKS.man);
    tr.to(0.25, { H: [c.H[0], add(j.sh[1], [10 * k, -30 * k])], hOn: [1, 0], fist: [0, 1] });
    tr.to(0.18, { H: [c.H[0], add(j.sh[1], [12 * k, -50 * k])], fx: "stars" });
    tr.to(0.3, { H: [c.H[0], add(j.sh[1], [14 * k, -24 * k])] });
    tr.to(0.18, { H: [c.H[0], add(j.sh[1], [12 * k, -50 * k])], fx: "stars" });
    tr.to(0.35, { H: [c.H[0], add(j.sh[1], [20 * k, -24 * k])], armBend: [[-1, 0.7], [1, 0.1]], flex: [0, 1] });
    tr.to(1.1, {});
    // clear, and come back as the first frame
    tr.to(0.45, { op: 0 });
    const back = Object.assign(onGround(GYM_B, 1, POSE.idle), { op: 0 });
    tr.to(0.05, back);
    tr.to(20 - tr.last().t, { op: 1 });
    return tr;
  }

  const ANA_B = [176, 458];
  const BEA_B = [108, 458];
  function duoTracks() {
    const ga = (p, extra) => Object.assign(onGround(ANA_B, 0.95, p), extra || {});
    const gb = (p, extra) => Object.assign(onGround(BEA_B, 0.95, p), extra || {});
    const ana = new Track(ga(POSE.idle));
    const bea = new Track(gb(POSE.idle));
    ana.to(1.2, ga(POSE.idle)).to(0.35, ga(POSE.photo, { glow: 0.9 })).to(3.9, ga(POSE.photo, { glow: 0.9 }));
    bea.to(1.2, gb(POSE.idle)).to(0.4, gb(POSE.watch)).to(3.85, gb(POSE.watch));
    ana.to(0.35, ga(POSE.point)).to(1.15, ga(POSE.point));
    bea.to(0.35, gb(POSE.point)).to(1.15, gb(POSE.point));
    // 3, 2, 1, GO!
    [ana, bea].forEach((tr, n) => {
      const g = n ? gb : ga;
      tr.to(0.3, g(POSE.ready));
      for (let i = 0; i < 2; i++) tr.to(0.22, g(POSE.readyHi)).to(0.23, g(POSE.ready));
      tr.to(0.0001, {});
    });
    // race to the wall
    walkTo(ana, [CRACK(430) + 2, 432], 0.64, 4, 1.0, true);
    walkTo(bea, [SEAM(430) + 2, 432], 0.64, 5, 1.0, true);
    const fa = ana.keys.length - 1;
    const fb = bea.keys.length - 1;
    let dynoDone = false;
    climb(ana, CRACK, { plan: (n, y) => (n === 3 ? "slip" : !dynoDone && y < 200 ? ((dynoDone = true), "dyno") : "") });
    climb(bea, SEAM, {});
    // Same pace for both; Ana loses time to the slip and wins it back with the dyno.
    const pace = (16.4 - bea.keys[fb].t) / (bea.last().t - bea.keys[fb].t);
    fit(bea, fb, 16.4);
    // Ana is a touch slower until the dyno, which wins it all back.
    const t0 = ana.keys[fa].t;
    ana.keys.forEach((key, i) => { if (i > fa) key.t = t0 + (key.t - t0) * pace * 1.15; });
    fit(ana, ana.dynoAt, 16.4);
    // a high five at the top, twice
    const a = ana.last(), b = bea.last();
    const ja = joints(a, LOOKS.ana), jb = joints(b, LOOKS.bea);
    const meet = mix(ja.sh[1], jb.sh[0], 0.5);
    const up = add(meet, [0, -22 * a.s]);
    for (let i = 0; i < 2; i++) {
      ana.to(i ? 0.3 : 0.35, { H: [a.H[0], add(up, [-6 * a.s, 0])], hOn: [1, 0] });
      bea.to(i ? 0.3 : 0.35, { H: [add(up, [6 * b.s, 0]), b.H[1]], hOn: [0, 1] });
      ana.to(0.12, { H: [a.H[0], add(up, [-2 * a.s, 0])], fx: "five" });
      bea.to(0.12, { H: [add(up, [2 * b.s, 0]), b.H[1]] });
    }
    ana.to(0.4, { H: [a.H[0], add(ja.sh[1], [8 * a.s, -40 * a.s])], fist: [0, 1] });
    bea.to(0.4, { H: [add(jb.sh[0], [-8 * b.s, -40 * b.s]), b.H[1]], fist: [1, 0] });
    [[ana, ga], [bea, gb]].forEach(([tr, g]) => {
      tr.to(19.05 - tr.last().t, {});
      tr.to(0.45, { op: 0 });
      tr.to(0.05, Object.assign(g(POSE.idle), { op: 0 }));
      tr.to(20 - tr.last().t, { op: 1 });
    });
    return [ana, bea];
  }

  // ---- drawing ----
  const pair = duo ? duoTracks() : null;
  const people = duo
    ? [{ tr: pair[0], lk: LOOKS.ana }, { tr: pair[1], lk: LOOKS.bea }]
    : [{ tr: gymTrack(), lk: LOOKS.man }];
  people.forEach((p, n) => {
    p.g = document.createElementNS(NS, "g");
    p.g.setAttribute("id", "climber-" + n);
    p.shadow = document.createElementNS(NS, "use");
    p.shadow.setAttribute("href", "#climber-" + n);
    p.shadow.setAttribute("filter", "url(#onRock)");
    p.ground = document.createElementNS(NS, "ellipse");
    p.ground.setAttribute("fill", "#5a4630");
    p.fx = document.createElementNS(NS, "g");
    layer.appendChild(p.ground);
    layer.appendChild(p.shadow);
    layer.appendChild(p.g);
    layer.appendChild(p.fx);
  });

  const STAR = "M0-9l2.6 5.6 6.1.7-4.5 4.2 1.2 6-5.4-3-5.4 3 1.2-6-4.5-4.2 6.1-.7z";
  function effects(st, fig) {
    const k = st.s;
    let g = "";
    if (st.puff) {
      const c = add(fig.j.P, [-2 * k, -4 * k]);
      const r = 1 + (st.fxu || 0) * 1.5;
      g += '<g fill="#fffaf6" opacity="' + f1(0.8 * (1 - (st.fxu || 0) * 0.6)) + '">' + circle(add(c, [-6 * r, -6 * r]), 4 * r) +
        circle(add(c, [3 * r, -9 * r]), 3 * r) + circle(add(c, [8 * r, -3 * r]), 3.5 * r) + "</g>";
    }
    if (st.fx === "stars" || st.fx === "five" || st.fx === "catch") {
      const u = st.fxu || 0;
      const at = st.fx === "catch" ? mix(fig.arms[0].hand, fig.arms[1].hand, 0.5) : fig.arms[1].hand;
      const n = st.fx === "catch" ? 3 : 5;
      for (let i = 0; i < n; i++) {
        const a = -Math.PI / 2 + (i - (n - 1) / 2) * 0.7;
        const d = (8 + 16 * u) * k;
        const p = add(at, [Math.cos(a) * d, Math.sin(a) * d]);
        if (st.fx === "catch") {
          g += '<path d="M' + pt(add(at, [Math.cos(a) * 6 * k, Math.sin(a) * 6 * k])) + "L" + pt(p) + '" stroke="#fffaf6" stroke-width="' + f1(2.2 * k) + '" stroke-linecap="round" opacity="' + f1(1 - u) + '"/>';
        } else {
          g += '<path transform="translate(' + pt(p) + ") scale(" + f1(k * (0.7 + 0.5 * u)) + ')" d="' + STAR + '" fill="#e8b83a" stroke="#fffaf6" stroke-width="1.2" opacity="' + f1(1 - u * 0.8) + '"/>';
        }
      }
    }
    if (st.say) {
      const h = fig.j.head;
      g += '<text x="' + f1(h[0] + 14 * k) + '" y="' + f1(h[1] - 12 * k) + '" font-family="Iowan Old Style, Palatino, Georgia, serif" font-size="' + f1(26 * k) + '" font-weight="700" fill="#c24e2f">!</text>';
    }
    return g;
  }

  function draw(t) {
    people.forEach((p) => {
      const st = settle(p.tr.at(t), p.lk);
      const fig = figure(st, p.lk);
      p.g.innerHTML = fig.svg;
      p.g.setAttribute("opacity", f1(st.op));
      p.fx.innerHTML = effects(st, fig);
      const onWall = st.hang || st.mode === "back" && !st.walk;
      const off = (3 + (st.wall || 0) * 4) * st.s;
      p.shadow.setAttribute("transform", "translate(" + f1(off) + " " + f1(off * 0.6) + ")");
      p.shadow.setAttribute("opacity", onWall ? f1(st.op) : "0");
      const feet = mix(st.F[0], st.F[1], 0.5);
      p.ground.setAttribute("cx", f1(feet[0] + 3 * st.s));
      p.ground.setAttribute("cy", f1(Math.max(st.F[0][1], st.F[1][1]) + 1));
      p.ground.setAttribute("rx", f1(34 * st.s));
      p.ground.setAttribute("ry", f1(7 * st.s));
      p.ground.setAttribute("opacity", f1(st.hang ? 0 : 0.3 * st.op));
    });
  }

  const still = art.querySelector(".rig-still");
  if (still) still.remove();
  const calm = window.matchMedia("(prefers-reduced-motion: reduce)");
  const clockEl = art.querySelector(".route-a");
  const started = performance.now();
  function now() {
    const anims = clockEl && clockEl.getAnimations ? clockEl.getAnimations() : [];
    const ms = anims.length && anims[0].currentTime != null ? anims[0].currentTime : performance.now() - started;
    return ((ms / 1000) % LOOP + LOOP) % LOOP;
  }
  function frame() {
    if (calm.matches) draw(6.3);
    else draw(now());
    requestAnimationFrame(frame);
  }
  frame();
})();
