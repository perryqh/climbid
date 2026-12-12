// The desk's scripts (web/desk/*.js, loaded in order by index.html), for tests
// that serve the page and its files themselves.
const fs = require('fs');
const path = require('path');

const NAMES = new Set(fs.readdirSync(path.join(__dirname, '..', 'desk')).filter((f) => f.endsWith('.js')));

// 'desk/<name>.js' when a request path is one of the desk's scripts (beside
// the page, wherever it's mounted), 'app/lines.js' for the route-line script
// the page loads first (the server serves it beside the page too: it holds the
// line colours), else null. Paths are relative to crates/server/web.
function deskScript(p) {
  if (/(^|\/)lines\.js$/.test(p)) return 'app/lines.js';
  const m = /\/desk\/([\w-]+\.js)$/.exec(p);
  return m && NAMES.has(m[1]) ? `desk/${m[1]}` : null;
}

module.exports = { deskScript };
