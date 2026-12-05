// Auto-shoot: a live camera view on the identify page that takes the photo by
// itself once the phone is held steady and the frame looks like rock. Fewer
// blurry shots and fewer "more rock" retakes than a hurried tap on the shutter.
//
// Everything here runs in the browser. Frames are looked at in a 64 x 48 copy
// and thrown away; only the one photo it takes goes on, to identify() as if the
// climber had taken it with the camera button.
"use strict";

const autoshoot = {
  // ---- What a frame looks like (pure: no DOM, tested with made-up frames) ----

  /** Size of the copy each frame is judged on. */
  SAMPLE_W: 64,
  SAMPLE_H: 48,
  /** Mean brightness (0 to 255) under which it's too dark: identify.js's TOO_DARK. */
  DARK: 35,
  /** Mean brightness over which the frame is blown out. */
  BRIGHT: 225,
  /** Share of sky and leaves over which there isn't enough rock in frame. */
  NOT_ROCK: 0.45,
  /** Mean brightness step between neighbouring pixels under which the frame is flat (fog, a hand, a wall of sky). */
  FLAT: 4,
  /** Mean change per pixel between two looks, over which the phone is moving. */
  SHAKY: 7,
  /** Rotation, in degrees per second, over which the phone is moving (from the gyro, when there is one). */
  TURNING: 20,
  /** How long it must stay steady and rocky before it shoots. */
  HOLD_MS: 900,
  /** How often a frame is looked at. */
  LOOK_MS: 120,

  /**
   * Numbers about one frame, from its RGBA pixels (`w` x `h`):
   * brightness (mean luma), sky and leaves (shares of pixels that look like
   * either), texture (mean luma step to the right and down neighbours) and gray
   * (the luma of every pixel, for comparing with the next frame).
   */
  frameStats(rgba, w, h) {
    const n = w * h;
    const gray = new Float32Array(n);
    let sum = 0, sky = 0, leaves = 0;
    for (let i = 0; i < n; i++) {
      const r = rgba[4 * i], g = rgba[4 * i + 1], b = rgba[4 * i + 2];
      const y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
      gray[i] = y;
      sum += y;
      // Blue sky, or sky so bright it's white. Quartzite can be pale, but not this pale.
      if ((b > r + 15 && b >= g && y > 100) || y > 240) sky++;
      // Trees, grass and moss: green clearly over red and blue.
      else if (g > r + 10 && g > b + 6) leaves++;
    }
    let step = 0, steps = 0;
    for (let yy = 0; yy < h; yy++) {
      for (let x = 0; x < w; x++) {
        const i = yy * w + x;
        if (x + 1 < w) { step += Math.abs(gray[i] - gray[i + 1]); steps++; }
        if (yy + 1 < h) { step += Math.abs(gray[i] - gray[i + w]); steps++; }
      }
    }
    return { brightness: sum / n, sky: sky / n, leaves: leaves / n, texture: steps ? step / steps : 0, gray };
  },

  /** Why a frame isn't worth sending: "dark", "bright", "more_rock" or "flat". Null: it looks like rock. */
  verdict(s) {
    if (s.brightness < this.DARK) return "dark";
    if (s.brightness > this.BRIGHT) return "bright";
    if (s.sky + s.leaves > this.NOT_ROCK) return "more_rock";
    if (s.texture < this.FLAT) return "flat";
    return null;
  },

  /** Mean change per pixel between two gray frames of the same size. */
  motion(a, b) {
    if (!a || !b || a.length !== b.length) return Infinity;
    let d = 0;
    for (let i = 0; i < a.length; i++) d += Math.abs(a[i] - b[i]);
    return d / a.length;
  },

  /**
   * Steady enough to shoot? `change`: motion() since the last look. `turning`:
   * the gyro's degrees per second, or null when there is no gyro (a laptop, or
   * an iPhone that said no to motion), in which case the picture alone decides.
   */
  steady(change, turning) {
    return change < this.SHAKY && (turning == null || turning < this.TURNING);
  },

  /**
   * One step of the countdown: how long it has been good so far, given the
   * time since the last look. Anything not good starts it again.
   */
  hold(heldMs, good, dtMs) {
    return good ? heldMs + dtMs : 0;
  },

  // What the viewfinder says for each reason.
  SAY: {
    dark: "Too dark. Turn toward the light, or face away from the sun.",
    bright: "Too bright. Shade the lens or face away from the sun.",
    more_rock: "Fill the frame with rock: less sky, fewer trees.",
    flat: "Point it at the wall.",
    shaky: "Hold steady…",
    ready: "Hold it there…",
  },

  // ---- The viewfinder ----

  el: null,
  stream: null,
  timer: null,
  /** The gyro's latest rotation rate, degrees per second, and when it came. */
  gyro: null,
  onMotion: null,

  /** True if this browser can show a live camera. */
  available() {
    return !!(navigator.mediaDevices && navigator.mediaDevices.getUserMedia);
  },

  build() {
    const box = document.createElement("div");
    box.id = "viewfinder";
    box.className = "viewfinder";
    box.hidden = true;
    box.setAttribute("role", "dialog");
    box.setAttribute("aria-label", "Auto-shoot camera");
    box.innerHTML = `<video playsinline muted></video>
<svg class="vf-ring" viewBox="0 0 100 100" aria-hidden="true"><circle class="track" cx="50" cy="50" r="44"/><circle class="fill" cx="50" cy="50" r="44" pathLength="100"/></svg>
<p class="vf-say" role="status"></p>
<div class="vf-bar"><button type="button" class="vf-cancel">Cancel</button><button type="button" class="vf-shutter" aria-label="Take it now"></button><span></span></div>`;
    document.body.append(box);
    box.querySelector(".vf-cancel").addEventListener("click", () => this.close());
    this.el = box;
    return box;
  },

  /**
   * Opens the camera. Call it from a tap (an iPhone asks for motion only then).
   * `onShot(file)` gets the photo it takes, as a JPEG File. Resolves false if
   * the camera can't be opened, after saying why in `onFail(text)`.
   */
  async open({ onShot, onFail }) {
    const box = this.el || this.build();
    this.askMotion();
    try {
      this.stream = await navigator.mediaDevices.getUserMedia({
        audio: false,
        video: { facingMode: { ideal: "environment" }, width: { ideal: 1920 }, height: { ideal: 1440 } },
      });
    } catch (e) {
      onFail(e && e.name === "NotAllowedError"
        ? "Camera access is off for ClimbID. Allow it in the browser's site settings, or use Take a photo."
        : "Couldn't open the camera here. Use Take a photo instead.");
      return false;
    }
    const video = box.querySelector("video");
    video.srcObject = this.stream;
    box.hidden = false;
    document.body.classList.add("vf-open");
    // Switching apps turns the camera off, from the moment it's on.
    this.onHide = () => { if (document.hidden) this.close(); };
    document.addEventListener("visibilitychange", this.onHide);
    const stream = this.stream;
    try { await video.play(); } catch (_) { /* muted inline video plays; if not, frames still arrive */ }
    if (this.stream !== stream) return false; // closed while it was starting
    const shoot = async () => {
      const file = await this.grab(video);
      this.close();
      if (file) {
        if (navigator.vibrate) navigator.vibrate(30);
        onShot(file);
      }
    };
    box.querySelector(".vf-shutter").onclick = shoot;
    this.watch(video, shoot);
    return true;
  },

  /** Looks at a frame every LOOK_MS and shoots once it has been good for HOLD_MS. */
  watch(video, shoot) {
    const c = document.createElement("canvas");
    c.width = this.SAMPLE_W;
    c.height = this.SAMPLE_H;
    const ctx = c.getContext("2d", { willReadFrequently: true });
    const say = this.el.querySelector(".vf-say");
    const fill = this.el.querySelector(".vf-ring .fill");
    let last = null, lastAt = performance.now(), held = 0, done = false;
    const look = () => {
      if (done || !this.stream) return;
      const now = performance.now();
      const dt = now - lastAt;
      lastAt = now;
      if (video.readyState >= 2 && video.videoWidth) {
        ctx.drawImage(video, 0, 0, c.width, c.height);
        const s = this.frameStats(ctx.getImageData(0, 0, c.width, c.height).data, c.width, c.height);
        const why = this.verdict(s);
        const turning = this.gyro && now - this.gyro.at < 500 ? this.gyro.rate : null;
        const still = this.steady(this.motion(last, s.gray), turning);
        last = s.gray;
        held = this.hold(held, !why && still, dt);
        say.textContent = this.SAY[why || (still ? "ready" : "shaky")];
        this.el.dataset.state = why || (still ? "ready" : "shaky");
        fill.style.strokeDashoffset = String(100 - Math.min(100, (100 * held) / this.HOLD_MS));
        if (held >= this.HOLD_MS) { done = true; shoot(); return; }
      }
      this.timer = setTimeout(look, this.LOOK_MS);
    };
    say.textContent = "Point at the wall and hold steady.";
    this.el.dataset.state = "starting";
    fill.style.strokeDashoffset = "100";
    look();
  },

  /** The current frame at the camera's full size, as a JPEG File. */
  async grab(video) {
    const w = video.videoWidth, h = video.videoHeight;
    if (!w || !h) return null;
    const c = document.createElement("canvas");
    c.width = w;
    c.height = h;
    c.getContext("2d").drawImage(video, 0, 0, w, h);
    const blob = await new Promise((ok) => c.toBlob(ok, "image/jpeg", 0.92));
    return blob ? new File([blob], "autoshoot.jpg", { type: "image/jpeg", lastModified: Date.now() }) : null;
  },

  /** Listens to the gyro, asking first where the browser wants that (iPhone). */
  async askMotion() {
    if (this.onMotion) return;
    this.onMotion = (e) => {
      const r = e.rotationRate;
      if (!r || r.alpha == null) return;
      this.gyro = { rate: Math.hypot(r.alpha || 0, r.beta || 0, r.gamma || 0), at: performance.now() };
    };
    if (typeof DeviceMotionEvent !== "undefined" && typeof DeviceMotionEvent.requestPermission === "function") {
      try { if ((await DeviceMotionEvent.requestPermission()) !== "granted") return; } catch (_) { return; }
    }
    window.addEventListener("devicemotion", this.onMotion);
  },

  /** Stops the camera and hides the viewfinder. */
  close() {
    clearTimeout(this.timer);
    this.timer = null;
    if (this.stream) for (const t of this.stream.getTracks()) t.stop();
    this.stream = null;
    if (this.onHide) document.removeEventListener("visibilitychange", this.onHide);
    this.onHide = null;
    if (!this.el) return;
    this.el.querySelector("video").srcObject = null;
    this.el.hidden = true;
    document.body.classList.remove("vf-open");
  },
};
