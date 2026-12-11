// Which browser engine a browser test runs in. Chromium unless CLIMBID_BROWSER
// says otherwise, so CI can run a few key tests in WebKit as well (Safari's
// engine) and catch Safari-only breakage in the module loading and main flows:
//
//   npx playwright install webkit
//   CLIMBID_BROWSER=webkit node crates/server/web/tests/lines_module.cjs
'use strict';

const playwright = require('playwright');

const NAME = process.env.CLIMBID_BROWSER || 'chromium';
if (!['chromium', 'webkit', 'firefox'].includes(NAME)) {
  throw new Error(`CLIMBID_BROWSER=${NAME}: expected chromium, webkit or firefox`);
}

/** Launches the chosen engine, saying which in the test's output. */
async function launch(options) {
  console.log(`browser: ${NAME}`);
  return playwright[NAME].launch(options);
}

module.exports = { NAME, launch };
