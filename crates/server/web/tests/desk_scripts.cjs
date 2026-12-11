// The desk's scripts (web/desk/*.js, loaded in order by index.html), for tests
// that serve the page and its files themselves.
const fs = require('fs');
const path = require('path');

const NAMES = new Set(fs.readdirSync(path.join(__dirname, '..', 'desk')).filter((f) => f.endsWith('.js')));

// 'desk/<name>.js' when a request path is one of the desk's scripts (beside
// the page, wherever it's mounted), else null.
function deskScript(p) {
  const m = /\/desk\/([\w-]+\.js)$/.exec(p);
  return m && NAMES.has(m[1]) ? `desk/${m[1]}` : null;
}

module.exports = { deskScript };
