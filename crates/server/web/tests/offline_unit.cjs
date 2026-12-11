// Unit tests for offline.js (issues 167 and 168): the Field Mode coverage
// verdict and its words, how old an on-phone answer's download is, and sizes.
// Plain node, no browser: offline_real.cjs and capture_coverage.cjs drive pages.
//
//   node crates/server/web/tests/offline_unit.cjs
'use strict';

const assert = require('node:assert/strict');
const { coverageCheck, offlineAge, offlineNote, offlineSize } = require('../app/offline.js');

const tests = {
  theVerdictIsIdentifysOwnAnswer() {
    assert.equal(coverageCheck.verdict({ status: 'match' }), 'well');
    assert.equal(coverageCheck.verdict({ status: 'match', new_view: false }), 'well');
    assert.equal(coverageCheck.verdict({ status: 'match', new_view: true }), 'just');
    assert.equal(coverageCheck.verdict({ status: 'no_match', suggestions: [{ area_uuid: 'a' }] }), 'not');
    assert.equal(coverageCheck.verdict({ status: 'no_match' }), 'not');
    assert.equal(coverageCheck.verdict({ status: 'no_coverage' }), 'none');
    assert.equal(coverageCheck.verdict(null), null);
  },

  wordsSayWhatToDoAndNameTheLinesAlreadyThere() {
    const resp = { status: 'match', area_name: 'Balanced Rock', on_phone: true, climbs: [{ name: 'Easy Street' }, { name: 'Hard Way' }] };
    const well = coverageCheck.words('well', resp);
    assert.match(well, /^Well covered from here\./);
    assert.match(well, /adds little/);
    assert.match(well, /\(Balanced Rock\)/);
    assert.match(well, /Lines already here: Easy Street, Hard Way\./);
    assert.match(well, /Checked on your phone\.$/);
    assert.match(coverageCheck.words('just', { ...resp, on_phone: false }), /^Only just covered.*would help/);
    assert.doesNotMatch(coverageCheck.words('just', { ...resp, on_phone: false }), /on your phone/);
    const not = coverageCheck.words('not', { status: 'no_match', area_name: 'X', climbs: [] });
    assert.match(not, /^Not covered from here\..*is needed\.$/);
    assert.doesNotMatch(not, /\(X\)/, 'a miss names no wall');
    assert.match(coverageCheck.words('none', { status: 'no_coverage', climbs: [] }), /^Nothing here yet/);
    assert.match(coverageCheck.words('no_signal', null), /Download the crag on Coverage/);
    assert.match(coverageCheck.words('failed', null), /^Couldn't check/);
    assert.equal(coverageCheck.words('nonsense', null), '');
  },

  anOnPhoneAnswerSaysHowOldItsDownloadIs() {
    const day = 86400000;
    const at = (days) => new Date(Date.now() - days * day).toISOString();
    assert.equal(offlineAge({}), 0);
    assert.equal(offlineAge({ crags: [{ built_at: at(3) }, { built_at: at(20) }] }), 20, 'the oldest crag');
    assert.equal(offlineAge({ crags: [{ built_at: 'not a time' }] }), 0);
    assert.equal(offlineNote({ status: 'match' }), '', 'a server answer adds nothing');
    assert.equal(offlineNote(null), '');
    assert.equal(offlineNote({ on_phone: true, crags: [{ built_at: at(2) }] }), ' Answered on your phone.');
    assert.match(offlineNote({ on_phone: true, crags: [{ built_at: at(15) }] }), /download 15 days old: update it on Coverage/);
  },

  sizesReadAsKilobytesOrMegabytes() {
    assert.equal(offlineSize(0), '1 KB');
    assert.equal(offlineSize(300 * 1024), '300 KB');
    assert.equal(offlineSize(9.4 * 1048576), '9.4 MB');
  },
};

for (const [name, t] of Object.entries(tests)) {
  t();
  console.log(`ok - ${name}`);
}
