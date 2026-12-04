// Where the phone is and which way it faces, for the identify and capture pages.
"use strict";

const sensors = {
  /** {lat, lng, accuracy_m, at}: the latest fix, `at` in ms since the epoch. Or null. */
  fix: null,
  /** Degrees from magnetic north, or null. */
  heading: null,

  /** Watches the location; `onText` gets a line to show the climber. */
  watch(onText) {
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
    };
    if (typeof DeviceOrientationEvent !== "undefined" && typeof DeviceOrientationEvent.requestPermission === "function") {
      try { if ((await DeviceOrientationEvent.requestPermission()) !== "granted") return; } catch (_) { return; }
      window.addEventListener("deviceorientation", on);
    } else {
      window.addEventListener("deviceorientationabsolute", on);
    }
  },
};
