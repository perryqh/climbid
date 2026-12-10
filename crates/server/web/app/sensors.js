// Where the phone is and which way it faces, for the identify and capture pages.
"use strict";

const sensors = {
  /** {lat, lng, accuracy_m, at}: the latest fix, `at` in ms since the epoch. Or null. */
  fix: null,
  /** Degrees from magnetic north, or null. */
  heading: null,
  /**
   * How the phone is tilted, from DeviceOrientation: `beta` (front to back,
   * -180 to 180; 90 is upright facing the horizon in portrait, more is looking
   * up) and `gamma` (side to side, -90 to 90). Null until a reading arrives.
   */
  pitch: null,
  roll: null,
  /** The reading when the page was last hidden, {heading, pitch, roll, at}. */
  hidden: null,

  /**
   * Watches the location; `onText` gets a line to show the climber. With
   * `pretendAt` (a wall from pretend.js), reports that wall's position instead
   * and never asks for the phone's: the fix carries `pretend: true`.
   */
  watch(onText, pretendAt = null) {
    if (pretendAt) {
      const at = () => { this.fix = { lat: pretendAt.lat, lng: pretendAt.lng, accuracy_m: 5, at: Date.now(), pretend: true }; };
      at();
      setInterval(at, 5000); // always fresh, as a real fix would be
      onText(`Location: pretending you're at ${pretendAt.name}`);
      return;
    }
    if (!("geolocation" in navigator)) { onText("Location: not available in this browser."); return; }
    navigator.geolocation.watchPosition(
      (p) => {
        this.fix = { lat: p.coords.latitude, lng: p.coords.longitude, accuracy_m: p.coords.accuracy, at: p.timestamp };
        onText(`Location: ±${Math.round(p.coords.accuracy)} m` + (this.heading == null ? "" : ` · facing ${Math.round(this.heading)}°`));
      },
      (e) => onText(`Location: ${e.message}.`),
      { enableHighAccuracy: true, maximumAge: 10000, timeout: 30000 },
    );
  },

  /** Starts the compass. Call it from a tap: an iPhone asks once, and only then. */
  async askCompass() {
    const on = (e) => {
      if (typeof e.webkitCompassHeading === "number") this.heading = e.webkitCompassHeading;   // iPhone
      else if (e.absolute && typeof e.alpha === "number") this.heading = (360 - e.alpha) % 360; // Android
      if (typeof e.beta === "number" && Number.isFinite(e.beta)) this.pitch = e.beta;
      if (typeof e.gamma === "number" && Number.isFinite(e.gamma)) this.roll = e.gamma;
    };
    if (typeof DeviceOrientationEvent !== "undefined" && typeof DeviceOrientationEvent.requestPermission === "function") {
      try { if ((await DeviceOrientationEvent.requestPermission()) !== "granted") return; } catch (_) { return; }
      window.addEventListener("deviceorientation", on);
    } else {
      window.addEventListener("deviceorientationabsolute", on);
    }
  },

  /**
   * Heading and tilt for a photo that just came back from the camera app. The
   * page gets no readings while the camera covers it, and fresh ones arrive as
   * soon as it's back (with the phone lowered), so the reading from when the
   * page was hidden is the one nearest the shot. Falls back to the latest
   * reading when the page wasn't hidden in the last `maxAgeMs`.
   */
  atShot(now = Date.now(), maxAgeMs = 5 * 60 * 1000) {
    const h = this.hidden;
    if (h && now - h.at >= 0 && now - h.at <= maxAgeMs) {
      return { heading: h.heading, pitch: h.pitch, roll: h.roll };
    }
    return { heading: this.heading, pitch: this.pitch, roll: this.roll };
  },
};

document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "hidden") {
    sensors.hidden = { heading: sensors.heading, pitch: sensors.pitch, roll: sensors.roll, at: Date.now() };
  }
});
