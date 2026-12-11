const $ = (s) => document.querySelector(s);
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const MARK = { direct: '✓', cp: '✓cp', partial: '◐', missing: '✗', na: '–' };
const WORD = { direct: 'on it', cp: 'copied', partial: 'partly', missing: 'missing', na: 'not expected (variant only)' };
const date = (t) => (t ? new Date(t * 1000).toISOString().slice(0, 10) : '');
let repos = [];

async function api(path, opts) {
  const r = await fetch(path, opts);
  const j = await r.json();
  if (!r.ok) throw new Error(j.error || r.statusText);
  return j;
}

function shortBranch(b) {
  return b.replace(/^[^/]+\/(release\/)?/, '');
}

function chips(presence) {
  return `<div class="chips">${presence
    .map((p) => {
      const env = p.kind === 'env';
      const name = env ? p.branch : shortBranch(p.branch);
      return `<span class="chip ${p.status}${env ? ' env' : ''}" title="${esc(p.branch)}${env ? ' (environment)' : ''}: ${WORD[p.status]}">${MARK[p.status]} ${esc(name)}</span>`;
    })
    .join('')}</div>`;
}

const badge = (c) => (c.variant ? ` <span class="badge" title="Not expected on the second line of a twin pair">${esc(c.variant_label || 'variant only')}</span>` : '');

function wiLine(w) {
  if (!w.title) return '';
  const info = [w.type, w.state].filter(Boolean).join(' · ');
  return `<div class="wi">#${esc(w.id)} ${esc(w.title)}${info ? ` <span>${esc(info)}</span>` : ''}</div>`;
}

function card(c) {
  const ids = [...c.work_items.map((w) => '#' + w.id), ...c.prs.map((p) => 'PR ' + p.id)].join(' · ');
  return `<div class="card" data-id="${c.id}">
    <h3>${esc(c.title)}${badge(c)}</h3>
    <div class="meta">${esc(c.repo)} · ${esc(ids || c.key)} · ${date(c.last_time)} · ${c.file_count} files</div>
    ${c.work_items.map(wiLine).join('')}
    ${c.summary ? `<p class="summary">${esc(c.summary)}</p>` : ''}
    ${chips(c.presence)}
  </div>`;
}

// --- tabs ---
document.querySelectorAll('nav button').forEach((b) =>
  b.addEventListener('click', () => {
    document.querySelectorAll('nav button').forEach((x) => x.classList.toggle('on', x === b));
    document.querySelectorAll('main section').forEach((s) => (s.hidden = s.id !== 'tab-' + b.dataset.tab));
    if (b.dataset.tab === 'matrix') loadMatrix();
  }),
);

// --- search ---
let searchTimer;
$('#q').addEventListener('input', () => {
  clearTimeout(searchTimer);
  searchTimer = setTimeout(runSearch, 180);
});
async function runSearch() {
  const q = $('#q').value.trim();
  if (!q) return ($('#results').innerHTML = '');
  try {
    const res = await api(`/api/search?q=${encodeURIComponent(q)}&repo=${encodeURIComponent($('#repo').value)}`);
    $('#results').innerHTML = res.length ? res.map(card).join('') : '<p class="empty">Nothing found.</p>';
  } catch (e) {
    $('#results').innerHTML = `<p class="empty">${esc(e.message)}</p>`;
  }
}
$('#results').addEventListener('click', (e) => {
  const c = e.target.closest('.card');
  if (c) openChange(c.dataset.id);
});

// --- detail ---
async function openChange(id) {
  const c = await api(`/api/change/${id}`);
  const links = [
    ...c.work_items.map((w) => (w.url ? `<a href="${esc(w.url)}" target="_blank">#${esc(w.id)}</a>` : '#' + esc(w.id))),
    ...c.prs.map((p) => (p.url ? `<a href="${esc(p.url)}" target="_blank">PR ${esc(p.id)}</a>` : 'PR ' + esc(p.id))),
  ].join(' · ');
  portPlans = c.port || [];
  const ports = portPlans
    .map((p, i) => `<button class="port" data-port="${i}" title="${p.commits.length} commit(s) to cherry-pick">Port → ${esc(shortBranch(p.branch))}</button>`)
    .join(' ');
  $('#detail-body').innerHTML = `
    <h2>${esc(c.title)}${badge(c)}</h2>
    <div class="meta" style="color:var(--dim);font:12px var(--mono)">${esc(c.repo)} · ${esc(c.key)} ${links ? '· ' + links : ''}</div>
    ${c.work_items.map(wiLine).join('')}
    ${c.summary ? `<p>${esc(c.summary)}</p>` : ''}
    ${c.keywords ? `<p style="color:var(--dim);font-size:12px">${esc(c.keywords)}</p>` : ''}
    <h4>Branches</h4>${chips(c.presence)}
    ${ports ? `<div class="ports">${ports}</div><div id="port-plan"></div>` : ''}
    <h4>Commits</h4>
    ${c.commits
      .map(
        (x) => `<div class="commit">
          <code>${x.url ? `<a href="${esc(x.url)}" target="_blank">${x.sha.slice(0, 10)}</a>` : x.sha.slice(0, 10)}</code>
          <span class="sub">${esc(x.subject)}${x.merge ? ' <span class="st">(merge)</span>' : ''}</span>
          <span class="br">${date(x.time)} · ${esc(x.author)} · ${x.branches.map(shortBranch).map(esc).join(', ') || 'not on a tracked branch'}</span>
        </div>`,
      )
      .join('')}
    <h4>Files (${c.file_count})</h4><div class="files">${c.files.map(esc).join('\n')}</div>`;
  $('#detail').hidden = false;
}
let portPlans = [];
$('#detail-body').addEventListener('click', (e) => {
  const b = e.target.closest('button[data-port]');
  if (b) return showPort(portPlans[+b.dataset.port]);
  const copy = e.target.closest('#btn-copy-port');
  if (copy) navigator.clipboard.writeText(copy.dataset.script).then(() => (copy.textContent = 'Copied'));
});
function showPort(p) {
  const skipped = p.commits.filter((x) => x.skip).length;
  $('#port-plan').innerHTML = `
    <p class="hint">${p.commits.length - skipped} commit(s) onto ${esc(p.branch)}, oldest first, on a new local branch. Nothing is pushed.${
      skipped ? ` ${skipped} variant-only commit(s) are commented out.` : ''
    }</p>
    <pre class="script">${esc(p.script)}</pre>
    <button id="btn-copy-port" data-script="${esc(p.script)}">Copy script</button>
    ${p.url ? ` <a class="port" href="${esc(p.url)}" target="_blank">Open in porter</a>` : ''}`;
}
$('#close').addEventListener('click', () => ($('#detail').hidden = true));
document.addEventListener('keydown', (e) => e.key === 'Escape' && ($('#detail').hidden = true));

// --- matrix ---
let matrixTimer;
$('#mq').addEventListener('input', () => {
  clearTimeout(matrixTimer);
  matrixTimer = setTimeout(loadMatrix, 200);
});
$('#missing').addEventListener('change', loadMatrix);
async function loadMatrix() {
  const repo = $('#repo').value || (repos[0] && repos[0].name);
  if (!repo) return;
  try {
    const m = await api(`/api/matrix?repo=${encodeURIComponent(repo)}&missing=${$('#missing').checked}&q=${encodeURIComponent($('#mq').value)}`);
    const env = (i) => m.kinds && m.kinds[i] === 'env';
    $('#matrix').innerHTML = `<table><thead><tr><th>change</th><th>title</th>${m.branches
      .map((b, i) => `<th title="${esc(b)}${env(i) ? ' (environment)' : ''}" class="${env(i) ? 'env' : ''}">${esc(env(i) ? b : shortBranch(b))}</th>`)
      .join('')}</tr></thead><tbody>${m.rows
      .map(
        (r) => `<tr data-id="${r.id}"><td class="key">${esc(r.key)}</td><td class="title" title="${esc(r.title)}">${esc(r.title)}</td>${r.cells
          .map((s, i) => `<td class="cell ${s}${env(i) ? ' env' : ''}" title="${WORD[s]}">${MARK[s]}</td>`)
          .join('')}</tr>`,
      )
      .join('')}</tbody></table>`;
  } catch (e) {
    $('#matrix').innerHTML = `<p class="empty">${esc(e.message)}</p>`;
  }
}
$('#matrix').addEventListener('click', (e) => {
  const tr = e.target.closest('tr[data-id]');
  if (tr) openChange(tr.dataset.id);
});

// --- compare ---
let lastPicks = [];
$('#btn-compare').addEventListener('click', async () => {
  const repo = $('#repo').value || repos[0].name;
  $('#compare').innerHTML = '<p class="empty">Comparing…</p>';
  try {
    const r = await api(`/api/compare?repo=${encodeURIComponent(repo)}&source=${encodeURIComponent($('#src').value)}&destination=${encodeURIComponent($('#dst').value)}`);
    lastPicks = r.missing.map((m) => m.cherry_pick);
    $('#btn-copy').hidden = !lastPicks.length;
    const row = (m) => `<div class="commit">
            <code>${m.sha.slice(0, 10)}</code>
            <span class="sub">${esc(m.subject)}${m.merge ? ' <span class="st">(merge)</span>' : ''}</span>
            <span class="br">${date(m.time)}${m.change ? ` · <a href="#" data-id="${m.change.id}">${esc(m.change.key)}</a>` : ''} · <span class="pick">${esc(m.cherry_pick)}</span></span>
          </div>`;
    const v = r.variant_only || [];
    $('#compare').innerHTML =
      `<p class="hint">${r.missing.length} missing · ${r.already_there} already there under another SHA${
        v.length ? ` · ${v.length} ${esc(r.variant_label)}, not to be ported` : ''
      }</p>` +
      r.missing.map(row).join('') +
      (v.length ? `<details class="variant"><summary>${v.length} ${esc(r.variant_label)} (left out of the cherry-picks)</summary>${v.map(row).join('')}</details>` : '');
  } catch (e) {
    $('#compare').innerHTML = `<p class="empty">${esc(e.message)}</p>`;
  }
});
$('#compare').addEventListener('click', (e) => {
  const a = e.target.closest('a[data-id]');
  if (a) {
    e.preventDefault();
    openChange(a.dataset.id);
  }
});
$('#btn-copy').addEventListener('click', () => navigator.clipboard.writeText(lastPicks.join('\n')));

// --- repos, jobs ---
async function loadRepos() {
  repos = await api('/api/repos');
  const sel = $('#repo');
  const cur = sel.value;
  sel.innerHTML = (repos.length > 1 ? '<option value="">All repos</option>' : '') + repos.map((r) => `<option>${esc(r.name)}</option>`).join('');
  if (cur) sel.value = cur;
  fillBranches();
}
function fillBranches() {
  const r = repos.find((x) => x.name === $('#repo').value) || repos[0];
  if (!r) return;
  const envs = r.environments || [];
  const opts =
    r.branches.map((b) => `<option>${esc(b)}</option>`).join('') +
    (envs.length ? `<optgroup label="Environments">${envs.map((e) => `<option value="${esc(e.name)}">${esc(e.name)} (${esc(e.ref)})</option>`).join('')}</optgroup>` : '');
  const [s, d] = [$('#src').value, $('#dst').value];
  $('#src').innerHTML = opts;
  $('#dst').innerHTML = opts;
  const twin = r.twins && r.twins[0];
  $('#src').value = s || (twin ? twin[0] : r.branches[0]);
  $('#dst').value = d || (twin ? twin[1] : r.branches[1] || r.branches[0]);
}
$('#repo').addEventListener('change', () => {
  fillBranches();
  runSearch();
  if (!$('#tab-matrix').hidden) loadMatrix();
});

let polling = false;
async function pollJob() {
  if (polling) return;
  polling = true;
  try {
    for (;;) {
      const s = await api('/api/status');
      $('#btn-enrich').textContent = s.enrich_pending ? `Describe (${s.enrich_pending})` : 'Describe';
      $('#btn-enrich').disabled = !s.claude;
      const box = $('#job');
      box.hidden = !s.job.message;
      box.textContent = (s.job.running ? '⟳ ' : '') + s.job.message;
      if (!s.job.running) break;
      await new Promise((r) => setTimeout(r, 1500));
    }
    await loadRepos();
  } finally {
    polling = false;
  }
}
$('#btn-index').addEventListener('click', async () => {
  await api('/api/index?fetch=true', { method: 'POST' });
  pollJob();
});
$('#btn-import').addEventListener('click', () => $('#csv').click());
$('#csv').addEventListener('change', async () => {
  const file = $('#csv').files[0];
  if (!file) return;
  const repo = $('#repo').value || (repos[0] && repos[0].name);
  const box = $('#job');
  box.hidden = false;
  try {
    const r = await api(`/api/import?repo=${encodeURIComponent(repo)}`, { method: 'POST', body: await file.text() });
    box.textContent = `${r.imported} work item titles imported into ${repo}`;
  } catch (e) {
    box.textContent = `import failed: ${e.message}`;
  }
  $('#csv').value = '';
  runSearch();
});
$('#btn-enrich').addEventListener('click', async () => {
  await api('/api/enrich?limit=200', { method: 'POST' });
  pollJob();
});

loadRepos().then(pollJob);
