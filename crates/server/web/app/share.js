// Share an answer: the climber's photo with its route lines drawn on, a legend
// of the climbs, and a small ClimbID mark, as one JPEG to send or post.
//
// Drawn here in the browser from the photo the phone already has. Nothing goes
// to the server, and the image carries no EXIF, so no location either.
"use strict";

const SHARE_QUALITY = 0.9;
// Most climbs named under the photo; the rest are summed up in one line.
const SHARE_LEGEND_MAX = 10;
// The app icon's paths (the favicon's), in its own 108 x 108 box.
const MARK_PIN = "M54 84C54 84 30 62 30 46a24 24 0 0 1 48 0C78 62 54 84 54 84Z";
const MARK_PEAK = "M38 58L48 36L54 42L60 30L70 58Z";
const MARK_ROUTE = "M50 57C52 51 51 47 55 42S59 35 60 32";

/** The climbs in the order drawAnswer lists them, each with its colour and number. */
function shareClimbs(resp) {
  return resp.climbs.map((c, i) => ({ ...c, n: i + 1, color: LINE_COLORS[i % LINE_COLORS.length] }));
}

/**
 * The share image for `resp` on `photo` (a Blob): a canvas as wide as the photo,
 * the photo with its lines on top and a legend band under it. Returns the canvas.
 */
async function shareCanvas(photo, resp) {
  const bmp = await createImageBitmap(photo);
  const W = bmp.width, H = bmp.height;
  // Everything is sized from the photo's width, so a 1600 px photo and a 900 px one look alike.
  const u = W / 400;
  const climbs = shareClimbs(resp);
  const listed = climbs.slice(0, SHARE_LEGEND_MAX);
  const more = climbs.length - listed.length;
  const row = 15 * u;
  const pad = 10 * u;
  const head = resp.area_name ? 18 * u : 0;
  const rows = listed.length + (more > 0 ? 1 : 0);
  const band = Math.ceil(pad * 2 + head + Math.max(rows * row, 22 * u));

  const c = document.createElement("canvas");
  c.width = W;
  c.height = H + band;
  const x = c.getContext("2d");
  x.drawImage(bmp, 0, 0);
  bmp.close();

  // The lines, as on screen: a dark halo under each colour, dashed where approximate.
  x.lineJoin = "round";
  x.lineCap = "round";
  for (const cl of climbs) {
    if (!cl.line || cl.line.points.length < 2) continue;
    const pts = cl.line.points.map(([px, py]) => [px * W, py * H]);
    const path = new Path2D();
    pts.forEach(([px, py], i) => (i ? path.lineTo(px, py) : path.moveTo(px, py)));
    x.setLineDash([]);
    x.strokeStyle = "rgba(0,0,0,.55)";
    x.lineWidth = 2.6 * u;
    x.stroke(path);
    x.setLineDash(cl.tier === "dashed" ? [5 * u, 4 * u] : []);
    x.strokeStyle = cl.color;
    x.lineWidth = 1.5 * u;
    x.stroke(path);
    // Its number at the top of the line, where the climb ends.
    const [tx, ty] = pts.reduce((a, b) => (b[1] < a[1] ? b : a));
    badge(x, cl.n, cl.color, tx, Math.max(ty, 8 * u), 7 * u);
  }
  x.setLineDash([]);

  // The legend band.
  x.fillStyle = "#24382e";
  x.fillRect(0, H, W, band);
  let y = H + pad;
  x.textBaseline = "middle";
  x.textAlign = "left";
  // Room on the right for the mark.
  const markW = 92 * u;
  const textW = W - pad * 2 - markW;
  if (head) {
    x.fillStyle = "#f3ece2";
    x.font = `700 ${11 * u}px system-ui, -apple-system, "Segoe UI", sans-serif`;
    x.fillText(fit(x, resp.area_name, textW), pad, y + head / 2);
    y += head;
  }
  for (const cl of listed) {
    badge(x, cl.n, cl.color, pad + 6 * u, y + row / 2, 6 * u);
    x.fillStyle = "#f3ece2";
    x.font = `${9 * u}px system-ui, -apple-system, "Segoe UI", sans-serif`;
    const label = cl.grade ? `${cl.name}  ${cl.grade}` : cl.name;
    x.fillText(fit(x, label, textW - 16 * u), pad + 16 * u, y + row / 2);
    y += row;
  }
  if (more > 0) {
    x.fillStyle = "#cfd8d2";
    x.font = `${8.5 * u}px system-ui, -apple-system, "Segoe UI", sans-serif`;
    x.fillText(`and ${more} more`, pad + 16 * u, y + row / 2);
  }
  mark(x, W - pad - markW, H + band - pad - 22 * u, u);
  return c;
}

/** A numbered disc in a climb's colour. */
function badge(x, n, color, cx, cy, r) {
  x.beginPath();
  x.arc(cx, cy, r, 0, Math.PI * 2);
  x.fillStyle = color;
  x.fill();
  x.lineWidth = r / 4;
  x.strokeStyle = "rgba(0,0,0,.6)";
  x.stroke();
  x.fillStyle = "#1c1915";
  x.font = `700 ${r * 1.15}px system-ui, -apple-system, "Segoe UI", sans-serif`;
  x.textAlign = "center";
  x.textBaseline = "middle";
  x.fillText(String(n), cx, cy + r * 0.05);
  x.textAlign = "left";
}

/** The ClimbID mark, 92u x 22u from (left, top): the icon, the name and the address. */
function mark(x, left, top, u) {
  const s = 22 * u;
  x.save();
  x.translate(left, top);
  x.fillStyle = "#f3ece2";
  roundRect(x, 0, 0, s, s, 5 * u);
  x.fill();
  x.translate(s / 2, s / 2 + 0.3 * u);
  x.scale((0.48 * s) / 32, (0.48 * s) / 32);
  x.translate(-54, -53);
  x.fillStyle = "#24382e";
  x.fill(new Path2D(MARK_PIN));
  x.fillStyle = "#e8c4a0";
  x.fill(new Path2D(MARK_PEAK));
  x.strokeStyle = "#c24e2f";
  x.lineWidth = 3.6;
  x.lineCap = "round";
  x.stroke(new Path2D(MARK_ROUTE));
  x.restore();
  x.textAlign = "left";
  x.textBaseline = "alphabetic";
  x.fillStyle = "#f3ece2";
  x.font = `700 ${10 * u}px system-ui, -apple-system, "Segoe UI", sans-serif`;
  x.fillText("ClimbID", left + s + 5 * u, top + 10 * u);
  x.fillStyle = "#cfd8d2";
  x.font = `${7.5 * u}px system-ui, -apple-system, "Segoe UI", sans-serif`;
  x.fillText("climbid.app", left + s + 5 * u, top + 20 * u);
}

function roundRect(x, l, t, w, h, r) {
  x.beginPath();
  x.moveTo(l + r, t);
  x.arcTo(l + w, t, l + w, t + h, r);
  x.arcTo(l + w, t + h, l, t + h, r);
  x.arcTo(l, t + h, l, t, r);
  x.arcTo(l, t, l + w, t, r);
  x.closePath();
}

/** `text`, cut with an ellipsis to fit `width` in the current font. */
function fit(x, text, width) {
  if (x.measureText(text).width <= width) return text;
  let t = text;
  while (t.length > 1 && x.measureText(`${t}…`).width > width) t = t.slice(0, -1);
  return `${t.trimEnd()}…`;
}

/** File name for the image: climbid-<wall>.jpg, or climbid.jpg. */
function shareName(resp) {
  const wall = (resp.area_name || "").replace(/^\s*\d+[.:]\s*/, "").toLowerCase()
    .replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 40);
  return wall ? `climbid-${wall}.jpg` : "climbid.jpg";
}

/** The words that go with the image when shared. */
function shareText(resp) {
  const names = resp.climbs.slice(0, 3).map((c) => (c.grade ? `${c.name} (${c.grade})` : c.name));
  const rest = resp.climbs.length > 3 ? ` and ${resp.climbs.length - 3} more` : "";
  const wall = resp.area_name ? `${resp.area_name}: ` : "";
  return `${wall}${names.join(", ")}${rest}. Identified with ClimbID, climbid.app`;
}

/** The share image as a JPEG File. */
async function shareFile(photo, resp) {
  const c = await shareCanvas(photo, resp);
  const blob = await new Promise((ok, fail) => c.toBlob((b) => (b ? ok(b) : fail(new Error("toBlob"))), "image/jpeg", SHARE_QUALITY));
  return new File([blob], shareName(resp), { type: "image/jpeg", lastModified: Date.now() });
}

/** Saves `file` through a download link: where the Web Share API can't take files. */
function downloadFile(file) {
  const a = document.createElement("a");
  a.href = URL.createObjectURL(file);
  a.download = file.name;
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(a.href), 10000);
}

/**
 * A "Share" button for an answer with climbs. The image is drawn as soon as the
 * button is made, so a tap shares straight away: Safari only lets a page open
 * the share sheet right after a tap. `entry` is a history entry (blob, resp).
 */
function shareButton(entry) {
  const b = document.createElement("button");
  b.type = "button";
  b.className = "button share-open";
  b.textContent = "Share image";
  const status = document.createElement("span");
  status.className = "muted share-status";
  status.setAttribute("role", "status");
  const wrap = document.createElement("span");
  wrap.className = "share";
  wrap.append(b, status);
  let file = null;
  const ready = shareFile(entry.blob, entry.resp).then((f) => { file = f; return f; });
  ready.catch(() => { b.disabled = true; status.textContent = "Couldn't draw the image in this browser."; });
  b.addEventListener("click", async () => {
    const f = file || (await ready.catch(() => null));
    if (!f) return;
    status.textContent = "";
    if (navigator.canShare && navigator.canShare({ files: [f] })) {
      try {
        await navigator.share({ files: [f], title: "ClimbID", text: shareText(entry.resp) });
        return;
      } catch (e) {
        if (e && e.name === "AbortError") return; // closed the share sheet
        // Not allowed here (or the sheet failed): save it instead.
      }
    }
    downloadFile(f);
    status.textContent = "Saved the image to your downloads.";
  });
  return wrap;
}
