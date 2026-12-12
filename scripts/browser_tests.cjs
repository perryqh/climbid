#!/usr/bin/env node
// Runs the web app's browser tests (crates/server/web/tests/*.cjs), a few at a
// time, and says which failed. With no file names it runs every test file in
// that folder, so a new test runs in CI without being listed anywhere.
//
//   node scripts/browser_tests.cjs                       # all of them
//   node scripts/browser_tests.cjs desk_save.cjs pretend.cjs
//   CLIMBID_BROWSER=webkit node scripts/browser_tests.cjs lines_module.cjs
//
// Options: --jobs N (files at once; default the CPU count, at most 4) and
// --timeout S (seconds a file may take; default 300).
//
// Each file is its own Node process with its own browser, and prints its own
// "ok" / "FAIL" lines. A file's output is shown when it finishes, all of it
// when it failed. Nothing is retried: a flaky test should show up as one.
'use strict';

const { spawn } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const DIR = path.join(__dirname, '..', 'crates', 'server', 'web', 'tests');

// Files in the folder that aren't tests run on their own.
const NOT_TESTS = new Map([
  ['browser.cjs', 'helper: picks the browser engine'],
  ['desk_scripts.cjs', 'helper: lists the desk scripts'],
  ['extract_real.cjs', 'needs the built extraction module (wasm job)'],
  ['offline_real.cjs', 'needs the built module and offline bundles (wasm job)'],
]);

function parseArgs(argv) {
  const out = { files: [], jobs: Math.min(4, os.availableParallelism()), timeout: 300 };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--jobs') out.jobs = Number(argv[++i]);
    else if (a === '--timeout') out.timeout = Number(argv[++i]);
    else if (a.startsWith('--')) throw new Error(`unknown option ${a}`);
    else out.files.push(path.basename(a));
  }
  if (!(out.jobs >= 1)) throw new Error('--jobs needs a number, 1 or more');
  if (!(out.timeout > 0)) throw new Error('--timeout needs a number of seconds');
  return out;
}

function allTests() {
  return fs
    .readdirSync(DIR)
    .filter((f) => f.endsWith('.cjs') && !NOT_TESTS.has(f))
    .sort();
}

function runOne(file, timeoutSecs) {
  return new Promise((resolve) => {
    const started = Date.now();
    const child = spawn(process.execPath, [path.join(DIR, file)], {
      cwd: path.join(__dirname, '..'),
      env: process.env,
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    let output = '';
    child.stdout.on('data', (d) => (output += d));
    child.stderr.on('data', (d) => (output += d));
    let timedOut = false;
    const timer = setTimeout(() => {
      timedOut = true;
      child.kill('SIGKILL');
    }, timeoutSecs * 1000);
    child.on('close', (code, signal) => {
      clearTimeout(timer);
      const secs = (Date.now() - started) / 1000;
      const ok = code === 0 && !timedOut;
      const why = timedOut ? `timed out after ${timeoutSecs} s` : signal ? `killed by ${signal}` : `exit ${code}`;
      resolve({ file, ok, secs, output, why });
    });
  });
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const files = opts.files.length ? opts.files : allTests();
  for (const f of files) {
    if (!fs.existsSync(path.join(DIR, f))) throw new Error(`no test ${f} in ${DIR}`);
  }
  const browser = process.env.CLIMBID_BROWSER || 'chromium';
  console.log(`${files.length} browser test files in ${browser}, ${opts.jobs} at a time\n`);

  const queue = [...files];
  const results = [];
  const started = Date.now();
  async function worker() {
    while (queue.length) {
      const r = await runOne(queue.shift(), opts.timeout);
      results.push(r);
      const mark = r.ok ? 'ok  ' : 'FAIL';
      console.log(`${mark} ${r.file} (${r.secs.toFixed(1)} s)${r.ok ? '' : ` ${r.why}`}`);
      if (!r.ok) console.log(`${r.output.trimEnd().replace(/^/gm, '     ')}\n`);
    }
  }
  await Promise.all(Array.from({ length: Math.min(opts.jobs, files.length) }, worker));

  const failed = results.filter((r) => !r.ok);
  const slowest = [...results].sort((a, b) => b.secs - a.secs).slice(0, 5);
  console.log(`\nslowest: ${slowest.map((r) => `${r.file} ${r.secs.toFixed(0)} s`).join(', ')}`);
  console.log(`${results.length - failed.length} passed, ${failed.length} failed in ${((Date.now() - started) / 1000).toFixed(0)} s`);
  if (failed.length) {
    console.log(`failed: ${failed.map((r) => r.file).join(' ')}`);
    process.exit(1);
  }
}

main().catch((e) => {
  console.error(e.message);
  process.exit(2);
});
