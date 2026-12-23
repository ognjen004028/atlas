// Environments from a screenshot of a releases dashboard. Claude reads the highlighted stages, git tells the commit of
// each, and the rows left ticked go into the draft of atlas.toml. Uses $, esc, api, date, set, edit and message from app.js.

// `run` changes when the panel is closed or reads another picture: answers to an older one are dropped.
const shot = { rows: [], run: 0, busy: false };

// The names given to cut-off stages, by repository, pipeline and position. Kept in this browser.
const stageNames = {
  key: (row) => `${set.good.repos[set.repo].name}|${row.key}`,
  all() {
    try {
      return JSON.parse(localStorage.getItem('atlas.stages')) || {};
    } catch {
      return {};
    }
  },
  save(rows) {
    const all = this.all();
    for (const r of rows) if (r.cut) all[this.key(r)] = r.name.trim();
    try {
      localStorage.setItem('atlas.stages', JSON.stringify(all));
    } catch {}
  },
};

function shotSay(text, bad) {
  $('#shot-say').textContent = text;
  $('#shot-say').style.color = bad ? 'var(--err)' : '';
}

function closeShot() {
  shot.run++;
  shot.busy = false;
  shot.rows = [];
  $('#shot').hidden = true;
  $('#shot-drop').hidden = false;
  $('#shot-remote-row').hidden = true;
  $('#shot-use').hidden = true;
  $('#shot-rows').innerHTML = '';
  shotSay('Claude reads the picture. Atlas does not keep it.');
}

async function readShot(file) {
  if (!file || shot.busy) return;
  if (!file.type.startsWith('image/')) return shotSay('That is not a picture.', true);
  if (file.size > 10e6) return shotSay('That picture is too large. Take one of just the list.', true);
  const run = ++shot.run;
  shot.busy = true;
  shotSay('Claude is reading the picture. This takes about 15 seconds…');
  try {
    const url = await new Promise((done, fail) => {
      const r = new FileReader();
      r.onload = () => done(r.result);
      r.onerror = () => fail(r.error);
      r.readAsDataURL(file);
    });
    const { rows } = await api('/api/environments/read', { method: 'POST', json: { media_type: file.type, data: url.slice(url.indexOf(',') + 1) } });
    if (run !== shot.run) return;
    const names = stageNames.all();
    shot.rows = rows.map((r) => ({ ...r, name: r.cut ? names[stageNames.key(r)] || '' : r.label, touched: false }));
    await matchShot(null);
  } catch (e) {
    if (run === shot.run) shotSay(e.message, true);
  } finally {
    if (run === shot.run) shot.busy = false;
  }
}

async function matchShot(remote) {
  const run = shot.run;
  const path = set.good.repos[set.repo].path;
  const releases = shot.rows.map(({ branch, created, commit }) => ({ branch, created, commit }));
  const m = await api('/api/environments/match', { method: 'POST', json: { path, remote, releases } });
  if (run !== shot.run) return;
  shot.rows.forEach((r, i) => (r.found = m.found[i]));
  $('#shot-remote').innerHTML = m.remotes.map((r) => `<option>${esc(r)}</option>`).join('');
  if (m.remote) $('#shot-remote').value = m.remote;
  $('#shot-remote-row').hidden = m.remotes.length < 2;
  $('#shot-drop').hidden = true;
  $('#shot-use').hidden = false;
  shotSay('What each stage has now. Check it, and name the stages that are cut off.');
  $('#shot-rows').innerHTML = shot.rows
    .map((r, i) => {
      const f = r.found;
      const commit = f.error
        ? `<div class="warn">${esc(f.error)}</div>`
        : `<div title="${f.estimate ? 'Estimated: the last commit on the branch before the release was created' : 'The commit in the picture'}">${f.estimate ? '≈ ' : ''}<code>${esc(f.sha.slice(0, 8))}</code> ${esc(f.subject)}, ${date(f.time)}</div>`;
      return `<div class="dep" data-i="${i}"><input type="checkbox" aria-label="Import this stage"${f.error ? ' disabled' : ''}>
        <input type="text" value="${esc(r.name)}" placeholder="${esc(r.label)}" aria-label="Environment name for ${esc(r.label)}" spellcheck="false">
        <div class="what">${esc(r.branch || 'no branch')}<div>${esc([r.release, r.created.replace('T', ' ')].filter(Boolean).join(', '))}</div>${commit}<div class="warn why"></div></div></div>`;
    })
    .join('');
  drawShot();
}

// Ticks and warnings, without drawing the inputs again: one of them may have the focus.
function drawShot() {
  const envs = set.good.repos[set.repo].environments;
  document.querySelectorAll('#shot-rows .dep').forEach((el) => {
    const r = shot.rows[+el.dataset.i];
    const name = r.name.trim();
    const old = envs.find((e) => e.name === name);
    const why = [];
    if (r.failed) why.push('The last deployment here did not succeed, so this may not be what is live.');
    if (!name) why.push('Cut off in the picture: type its name.');
    // An environment someone set up by hand may well be another one with the same name.
    if (old && !old.note) why.push(`Replaces ${name}, which points at ${old.ref}. Rename this one to keep both.`);
    const ready = !r.found.error;
    if (!r.touched) r.on = ready && !why.length;
    if (!ready || !name) r.on = false;
    el.querySelector('input[type=checkbox]').checked = r.on;
    if (old && old.note) why.push(`Updates ${name}: ${old.note}`);
    el.querySelector('.why').textContent = ready || !name ? why.join(' ') : '';
  });
  const n = shot.rows.filter((r) => r.on).length;
  $('#shot-use').disabled = !n;
  $('#shot-use').textContent = n ? `Add ${plural(n, 'environment', 'environments')} to settings` : 'Add to settings';
}

$('#shot-rows').addEventListener('input', (e) => {
  const r = shot.rows[+e.target.closest('.dep').dataset.i];
  if (e.target.type === 'checkbox') {
    r.on = e.target.checked;
    r.touched = true;
  } else {
    r.name = e.target.value;
    r.touched = false;
  }
  drawShot();
});

$('#shot-use').addEventListener('click', async () => {
  const on = shot.rows.filter((r) => r.on);
  const today = new Date().toLocaleDateString('sv');
  const environments = on.map((r) => ({
    name: r.name.trim(),
    git_ref: r.found.sha,
    note: `${[r.branch, r.release].filter(Boolean).join(', ')}, as of ${today}${r.found.estimate ? ' (≈)' : ''}`,
  }));
  await edit({ op: 'set_environments', environments });
  if ($('#set-msg').classList.contains('err')) return;
  stageNames.save(shot.rows.filter((r) => r.name.trim()));
  closeShot();
  message('ok', `${plural(on.length, 'environment is', 'environments are')} in the draft. Save and reload to use ${on.length === 1 ? 'it' : 'them'}.`);
});

$('#shot-open').addEventListener('click', () => {
  if (!$('#shot').hidden) return closeShot();
  $('#shot').hidden = false;
  $('#shot-drop').focus();
});
$('#shot-cancel').addEventListener('click', closeShot);
$('#shot-drop').addEventListener('click', () => $('#shot-file').click());
$('#shot-file').addEventListener('change', () => {
  readShot($('#shot-file').files[0]);
  $('#shot-file').value = '';
});
$('#shot-remote').addEventListener('change', (e) => matchShot(e.target.value).catch((x) => shotSay(x.message, true)));
// The rows belong to the repository they were read for.
$('#set-repo').addEventListener('change', closeShot);
document.addEventListener('paste', (e) => {
  if ($('#shot').hidden || $('#tab-settings').hidden || $('#shot-drop').hidden) return;
  const file = [...e.clipboardData.files].find((f) => f.type.startsWith('image/'));
  if (!file) return;
  e.preventDefault();
  readShot(file);
});
for (const type of ['dragover', 'dragleave', 'drop'])
  $('#shot-drop').addEventListener(type, (e) => {
    e.preventDefault();
    $('#shot-drop').classList.toggle('over', type === 'dragover');
    if (type === 'drop') readShot(e.dataTransfer.files[0]);
  });
