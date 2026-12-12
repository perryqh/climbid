// climbid-engine desk: pointer input and overlay drawing only.
// Reading, checking and writing sidecars is done by the Rust server (crates/server/src/desk.rs).
//
// The desk is split into classic scripts by feature, loaded in this order by
// index.html: state.js, server.js, carry.js, save.js, edit.js, pointer.js, walk.js, pieces.js, draw.js, list.js, walls.js, faces.js, checks.js, main.js.
// They share one global scope. Every part but main.js only declares things;
// main.js wires the page up.
'use strict';

const $ = (id) => document.getElementById(id);
const SVG = 'http://www.w3.org/2000/svg';
const COLORS = LINE_COLORS; // lines.js, loaded first: the same colours as Identify's answers
const SNAP = 0.015;        // fraction of the image diagonal
const HIT_POINT_PX = 10;   // screen pixels
const HIT_SEGMENT_PX = 7;
const TAP_SLOP_PX = 10;    // a finger that moves less than this is a tap, more is a drag
const MARKER_KEYS = { b: 'bolt', a: 'anchor', l: 'belay', p: 'piton', c: 'crux' };
const MARKER_LETTER = { bolt: 'B', anchor: 'A', belay: 'L', piton: 'P', crux: '!' };

let photos = [];
let trash = [];             // deleted photos, newest first
// Faces (docs/faces.md): a key photo drawn by hand and its angles, whose lines
// the server carries from the key. As GET api/faces lists them.
let faces = [];
let cur = null;            // { id, sidecar, saved, version }
let origins = new Map();   // climb uuid -> where this photo's line came from (server's view, as saved)
// How each line was drawn, by photo id then climb uuid, sent with each save so
// the server records it (x-line-methods). In memory only: a line from a draft
// kept over a reload saves as drawn by hand.
const lineMethods = new Map();
let climbs = { tagged: [], areas: [], area_name: null };
let sel = { line: -1, point: -1, mask: -1 };
let maskMode = false;
// Rock pieces: the open photo split into pieces by the nightly model, each
// flagged rock or not. In piece mode a tap flips the piece under it, and the
// rock pieces become the photo's rock mask, outlined in this browser by the
// server's own Rust code (lines.js, issue 183) after every tap.
let pieces = null;         // { id, list: [{ rings, rock }], flags: [bool], rust, preview } or null
let pieceMode = false;
let dirty = false;
let undoStack = [], redoStack = [];
let view = { s: 1, tx: 0, ty: 0 };
let lastPointer = null;    // image px
let spaceDown = false;
let drag = null;           // { kind: 'point'|'mask'|'pan'|'pinch', ... }
const pointers = new Map();
// /suggest/: one photo, the climber's own, from the phone's identify history.
const SUGGEST = document.body.dataset.mode === 'suggest';
// The licence text in index.html, by version (LICENCE_VERSION in crates/store/src/suggestions.rs).
const LICENCE_VERSION = 'lines-v1';
let hitScale = 1;          // fingers need bigger targets than a mouse
let tool = null;           // 'hidden' or a marker kind: what the next tap does
let penDown = false;       // while a pen touches the screen, the palm resting on it is ignored
const FOLLOW_KEY = 'climbid-desk-follow';
// Follow rock: each new segment is routed along the crack or edge between the
// two taps, in the browser when it can (see prepareRock), else by the server.
// Off in suggest mode (no server route there).
let follow = !SUGGEST && localGet(FOLLOW_KEY) === '1';
let following = 0;         // trace requests in flight
const TRACE_TIMEOUT_MS = 8000;

function localGet(k) { try { return localStorage.getItem(k); } catch { return null; } }
function localSet(k, v) { try { localStorage.setItem(k, v); } catch { /* private mode */ } }
// The walk through a photo's climbs: after Done, the next climb with no line is
// offered, left to right; the next tap on the photo starts its line.
let next = null;           // { climb } or { unnamed: true } waiting for its first tap, or null
let walkSkipped = new Set(); // climbs skipped on this photo, so the walk doesn't offer them again
// Lines drawn before they're named (issue 82) carry a desk-only climb id. They
// stay on this device (drafts) and are never sent to the server until named.
const UNNAMED = 'unnamed:';
const isUnnamed = (l) => l.climb_uuid.startsWith(UNNAMED);
let order = null;          // the Name by order panel: { source, offset } while open
