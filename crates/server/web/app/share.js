// Share an answer: the climber's photo with its route lines drawn on, a legend
// of the climbs, and a small ClimbID mark, as one JPEG to send or post.
//
// Drawn here in the browser from the photo the phone already has. Nothing goes
// to the server, and the image carries no EXIF, so no location either. Where
// everything goes comes from the Rust route-line module (lines.js), the same
// layout code native tests cover; this file paints it and handles sharing.
"use strict";

const SHARE_QUALITY = 0.9;
const SHARE_FONT = 'system-ui, -apple-system, "Segoe UI", sans-serif';

/**
 * The share image for `resp` on `photo` (a Blob): a canvas as wide as the photo,
 * the photo with its lines on top and a legend band under it. Returns the canvas.
 *
 * The layout (lines, dashes, badges, legend, mark) comes from Rust
 * (`climbid_engine_lines::share`, through lines.js); this only paints it.
 */
async function shareCanvas(photo, resp) {
  const bmp = await createImageBitmap(photo);
  const climbs = resp.climbs.map((c, i) => ({
    label: c.grade ? `${c.name}  ${c.grade}` : c.name,
    color: LINE_COLORS[i % LINE_COLORS.length],
    points: c.line ? c.line.points : [],
    dashed: c.tier === "dashed",
  }));
  let scene;
  try {
    scene = await climbidLines.shareScene(bmp.width, bmp.height, resp.area_name, climbs);
  } catch (e) {
    bmp.close();
    throw e;
  }
  const c = document.createElement("canvas");
  c.width = scene.width;
  c.height = scene.height;
  const x = c.getContext("2d");
  x.drawImage(bmp, 0, 0);
  bmp.close();
  paintScene(x, scene.shapes);
  return c;
}

/** Paints a share scene's shapes, in order (see `Scene::to_json` in crates/lines/src/share.rs). */
function paintScene(x, shapes) {
  x.lineJoin = "round";
  x.lineCap = "round";
  for (const s of shapes) {
    switch (s.shape) {
      case "rect":
        x.fillStyle = s.fill;
        x.fillRect(s.x, s.y, s.w, s.h);
        break;
      case "line": {
        x.beginPath();
        s.points.forEach(([px, py], i) => (i ? x.lineTo(px, py) : x.moveTo(px, py)));
        x.setLineDash(s.dash || []);
        x.strokeStyle = s.color;
        x.lineWidth = s.width;
        x.stroke();
        x.setLineDash([]);
        break;
      }
      case "disc":
        x.beginPath();
        x.arc(s.cx, s.cy, s.r, 0, Math.PI * 2);
        x.fillStyle = s.fill;
        x.fill();
        x.lineWidth = s.rim;
        x.strokeStyle = s.rim_color;
        x.stroke();
        break;
      case "text":
        x.font = `${s.bold ? "700 " : ""}${s.size}px ${SHARE_FONT}`;
        x.fillStyle = s.fill;
        x.textAlign = s.align;
        x.textBaseline = s.baseline;
        x.fillText(s.max == null ? s.text : fit(x, s.text, s.max), s.x, s.y);
        break;
      case "path": {
        x.save();
        x.setTransform(...s.transform);
        const p = new Path2D(s.d);
        if (s.fill) {
          x.fillStyle = s.fill;
          x.fill(p);
        }
        if (s.stroke) {
          x.strokeStyle = s.stroke;
          x.lineWidth = s.stroke_width;
          x.stroke(p);
        }
        x.restore();
        break;
      }
      default:
        break;
    }
  }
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
