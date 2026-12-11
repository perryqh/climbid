// climbid-engine desk: checked at the crag, and checks before Save.
// One of the desk's classic scripts, loaded in order by index.html (see state.js);
// they share one global scope.
'use strict';

// ---- Checked at the crag ----
//
// A line confirmed standing at the base of the climb, as against one drawn from
// memory or carried by the matcher. Recorded by the server against the line as
// saved, so a line changed since shows its check as out of date.

/** Today on this phone, YYYY-MM-DD: the day the climber stands at the base. */
function localDay(d = new Date()) {
  const p = (n) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
}

function checkText(c) {
  if (!c) return 'Not checked at the crag.';
  const who = c.by ? ` by ${c.by}` : '';
  return c.current
    ? `Checked at the crag ${c.checked_on}${who}.`
    : `Checked at the crag ${c.checked_on}${who}, but the line has changed since.`;
}

function renderCheck(l) {
  const o = origins.get(l.climb_uuid), c = o && o.check;
  const saved = lineState(l) === 'saved';
  $('check-state').textContent = saved ? checkText(c) : 'Save this line before marking it checked.';
  $('check-line').disabled = !saved || !!(c && c.current && c.checked_on === localDay());
  $('uncheck-line').hidden = !c;
}

async function setCheck(l, on) {
  const id = cur.id;
  const uri = `api/photos/${encodeURIComponent(id)}/checks/${encodeURIComponent(l.climb_uuid)}`;
  const r = on
    ? await api('PUT', uri, JSON.stringify({ checked_on: localDay() }))
    : await api('DELETE', uri);
  if (!cur || cur.id !== id) return;
  if (r.status !== 200 && r.status !== 204 && !(r.status === 404 && !on)) {
    $('check-state').textContent = `Not checked: ${failText(r)}`;
    return;
  }
  const o = origins.get(l.climb_uuid);
  if (o) {
    if (on) o.check = r.json; else delete o.check;
  }
  await loadOrigins();
  if (cur && cur.id === id && sel.line >= 0) renderCheck(lines()[sel.line]);
}

/**
 * Lists `issues` under the photo. `checked`: they come from this browser's
 * check of unsaved changes (recheck), not from the server.
 */
function showIssues(issues, saved, checked = false) {
  const ul = $('issues');
  ul.replaceChildren();
  ul.dataset.checked = checked ? '1' : '';
  if (!issues || !issues.length) {
    const li = document.createElement('li');
    li.className = 'ok';
    li.textContent = saved ? 'Saved, no issues.' : checked ? 'Not saved yet. No issues found.' : 'Not saved yet.';
    ul.appendChild(li); return;
  }
  if (checked) {
    const li = document.createElement('li');
    li.className = 'note'; li.textContent = 'Not saved yet. Save would report:';
    ul.appendChild(li);
  }
  for (const i of issues) {
    const li = document.createElement('li');
    li.className = i.level; li.textContent = `${i.at}: ${i.message}`;
    ul.appendChild(li);
  }
}

function hint(text) { $('hint').textContent = text; }

// ---------- checks before Save (issue 182) ----------
//
// The server's save checks (topo's validate, the same Rust) run in this browser
// on each edit, against the climb data the server has, so a problem shows while
// drawing instead of after Save. The server still checks on Save, including
// against the photo file itself.

let checker = null;

async function loadChecker() {
  if (typeof climbidLines === 'undefined') return;
  try {
    // The suggest page has no climb list to check against; its lines still get
    // the format checks.
    const r = SUGGEST ? null : await api('GET', 'api/climbs/all');
    checker = await climbidLines.checker(r && r.status === 200 ? r.json : null);
  } catch (_) {
    return;
  }
  recheck();
}

/** Shows what Save would report for the open photo's unsaved changes. */
function recheck() {
  if (!checker || !cur || !dirty) return;
  const { body } = toSave(cur.sidecar);
  // The suggest page's photo isn't one of the desk's files: no file name to match.
  const found = checker.check(body, SUGGEST ? '' : cur.id);
  showIssues(cur.photoIssue ? [cur.photoIssue, ...found] : found, false, true);
}
