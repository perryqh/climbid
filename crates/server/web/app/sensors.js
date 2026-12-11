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

// ---- A library photo's own location (Identify and Field Mode) ----

/**
 * What a library photo's EXIF says, as {gps: {lat, lng} or null, takenAt: ms
 * or null}. A library photo was taken somewhere else, maybe days ago, so it
 * goes with its own place and time, read here (re-encoding to a smaller copy
 * drops EXIF). Read by the server's own EXIF reader in the route-line module
 * (lines.js, issue 185); if that won't load, the hand reader below gives the
 * place only. Reads only the first 128 KB, where EXIF lives.
 */
async function exifFacts(file) {
  let head;
  try {
    head = new Uint8Array(await file.slice(0, 128 * 1024).arrayBuffer());
  } catch (_) {
    return { gps: null, takenAt: null };
  }
  if (typeof climbidLines !== "undefined") {
    try {
      const f = await climbidLines.exif(head);
      return { gps: f.gps ? { lat: f.gps[0], lng: f.gps[1] } : null, takenAt: exifTime(f.taken_at) };
    } catch (_) {
      // No module: the hand reader.
    }
  }
  try {
    return { gps: parseExifGps(new DataView(head.buffer)), takenAt: null };
  } catch (_) {
    return { gps: null, takenAt: null };
  }
}

/** The GPS position in a JPEG's EXIF, as {lat, lng}, or null if it has none. */
async function exifGps(file) {
  return (await exifFacts(file)).gps;
}

/**
 * EXIF's `taken_at` (topo::exif::TakenAt) as milliseconds. With the camera's
 * UTC offset it's exact; without one the camera's clock is taken as this
 * phone's time zone, which it nearly always is for a photo on this phone.
 */
function exifTime(t) {
  if (!t) return null;
  const { year, month, day, hour, minute, second, millis, offset_minutes: off } = t;
  const ms = off == null
    ? new Date(year, month - 1, day, hour, minute, second, millis).getTime()
    : Date.UTC(year, month - 1, day, hour, minute, second, millis) - off * 60_000;
  return Number.isFinite(ms) ? ms : null;
}

/** The hand EXIF reader, for when the route-line module won't load: GPS only. */
function parseExifGps(v) {
  if (v.getUint16(0) !== 0xffd8) return null;
  let at = 2;
  while (at + 4 <= v.byteLength) {
    const marker = v.getUint16(at);
    const len = v.getUint16(at + 2);
    if (marker === 0xffda || (marker & 0xff00) !== 0xff00) return null; // image data: no EXIF before it
    // APP1 holding "Exif\0\0", then a TIFF header.
    if (marker === 0xffe1 && v.getUint32(at + 4) === 0x45786966 && v.getUint16(at + 8) === 0) {
      return tiffGps(v, at + 10);
    }
    at += 2 + len;
  }
  return null;
}

function tiffGps(v, tiff) {
  const order = v.getUint16(tiff);
  if (order !== 0x4949 && order !== 0x4d4d) return null;
  const le = order === 0x4949;
  const u16 = (o) => v.getUint16(tiff + o, le);
  const u32 = (o) => v.getUint32(tiff + o, le);
  /** Entries of the IFD at `o`, by tag: the offset of each 12-byte entry. */
  const ifd = (o) => {
    const out = new Map();
    const n = u16(o);
    for (let i = 0; i < n; i++) out.set(u16(o + 2 + 12 * i), o + 2 + 12 * i);
    return out;
  };
  const gpsAt = ifd(u32(4)).get(0x8825);
  if (gpsAt == null) return null;
  const gps = ifd(u32(gpsAt + 8));
  /** Degrees from three RATIONALs (degrees, minutes, seconds). */
  const dms = (tag) => {
    const e = gps.get(tag);
    if (e == null || u16(e + 2) !== 5 || u32(e + 4) !== 3) return null;
    const data = u32(e + 8);
    let deg = 0;
    for (let i = 0; i < 3; i++) {
      const den = u32(data + 8 * i + 4);
      if (den === 0) return null;
      deg += u32(data + 8 * i) / den / 60 ** i;
    }
    return deg;
  };
  /** The one-letter reference (N, S, E or W), stored in the entry itself. */
  const ref = (tag) => {
    const e = gps.get(tag);
    return e == null ? null : String.fromCharCode(v.getUint8(tiff + e + 8));
  };
  let lat = dms(2);
  let lng = dms(4);
  if (lat == null || lng == null || (lat === 0 && lng === 0)) return null;
  if (ref(1) === "S") lat = -lat;
  if (ref(3) === "W") lng = -lng;
  if (Math.abs(lat) > 90 || Math.abs(lng) > 180) return null;
  return { lat, lng };
}
