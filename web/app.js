const $ = (s) => document.querySelector(s);
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const MARK = { direct: '✓', cp: '✓cp', partial: '◐', missing: '✗', na: '–' };
const WORD = { direct: 'on it', cp: 'copied', partial: 'partly', missing: 'missing', na: 'not expected (variant only)' };
const date = (t) => (t ? new Date(t * 1000).toISOString().slice(0, 10) : '');
let repos = [];

// Every request carries X-Atlas: the server refuses changes without it, which keeps other web pages out.
async function api(path, opts = {}) {
  const o = { ...opts, headers: { 'X-Atlas': '1', ...opts.headers } };
  if ('json' in o) {
    o.body = JSON.stringify(o.json);
    o.headers['Content-Type'] = 'application/json';
    delete o.json;
  }
  const r = await fetch(path, o);
  const j = await r.json();
  if (!r.ok) throw new Error(j.error || r.statusText);
  return j;
}

function shortBranch(b) {
  return b.replace(/^[^/]+\/(release\/)?/, '');
}

function chip(p) {
  const env = p.kind === 'env';
  const name = env ? p.branch : shortBranch(p.branch);
  return `<span class="chip ${p.status}${env ? ' env' : ''}" title="${esc(p.branch)}${env ? ' (environment)' : ''}: ${WORD[p.status]}">${MARK[p.status]} ${esc(name)}</span>`;
}
const branchesOf = (presence) => presence.filter((p) => p.kind !== 'env');
const envsOf = (presence) => presence.filter((p) => p.kind === 'env');
const chipRow = (list, label) =>
  !list.length
    ? ''
    : label
      ? `<div class="chips labelled"><span class="chips-label">${label}</span><div class="chips-list">${list.map(chip).join('')}</div></div>`
      : `<div class="chips">${list.map(chip).join('')}</div>`;

// Cards: branches on one row and environments on their own labelled row, so deployments are easy to spot.
function chips(presence) {
  const envs = envsOf(presence);
  return chipRow(branchesOf(presence), envs.length ? 'branches' : '') + chipRow(envs, 'environments');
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
    if (b.dataset.tab === 'settings') loadSettings();
    writeHash();
  }),
);
const showTab = (tab) => document.querySelector(`nav button[data-tab="${tab}"]`)?.click();

// --- filters (Search and Matrix) ---
// Each tab has its own filters; they and the tab's text live in the URL hash, so a filtered view can be bookmarked.
// Each reads in front of a branch name: "missing on release-5".
const WORDS = [
  ['gap', 'missing or partly on'],
  ['missing', 'missing on'],
  ['partial', 'partly on'],
  ['on', 'on'],
  ['direct', 'original on'],
  ['cp', 'copied to'],
  ['na', 'not expected on'],
];
const FIELDS = ['since', 'before', 'author', 'variant', 'wi_type', 'wi_state'];
const blankFilter = () => ({ has: [], since: '', before: '', author: '', variant: '', wi_type: '', wi_state: '', hide: [] });
const F = { search: blankFilter(), matrix: blankFilter() };
let facets = { authors: [], types: [], states: [] };
const conds = (f) => f.has.filter(([w, b]) => w && b);
const activeCount = (f) => conds(f).length + FIELDS.filter((k) => f[k]).length + (f.hide.length ? 1 : 0);

function filterParams(tab) {
  const f = F[tab];
  const p = new URLSearchParams();
  const has = conds(f).map(([w, b]) => `${w}@${b}`).join(',');
  if (has) p.set('has', has);
  for (const k of FIELDS) if (f[k]) p.set(k, f[k]);
  return p;
}

// Branches and environments a condition can name: the selected repo's, or every repo's on Search with All repos.
function targets(tab) {
  const name = $('#repo').value || (tab === 'matrix' && repos[0] ? repos[0].name : '');
  const seen = new Set();
  const out = [];
  for (const r of name ? repos.filter((x) => x.name === name) : repos) {
    for (const b of r.branches) if (!seen.has(b) && seen.add(b)) out.push({ name: b, label: shortBranch(b) });
    for (const e of r.environments || []) if (!seen.has(e.name) && seen.add(e.name)) out.push({ name: e.name, label: `${e.name} (environment)` });
  }
  // Short names that two remotes share would read the same: those show in full.
  const n = {};
  for (const t of out) n[t.label] = (n[t.label] || 0) + 1;
  for (const t of out) if (n[t.label] > 1) t.label = t.name;
  return out;
}

function summary(tab) {
  const f = F[tab];
  const word = (w) => (WORDS.find((x) => x[0] === w) || [w, w])[1];
  const label = (b) => (targets(tab).find((t) => t.name === b) || { label: b }).label;
  return [
    ...conds(f).map(([w, b]) => `${word(w)} ${label(b)}`),
    f.since && `since ${f.since}`,
    f.before && `until ${f.before}`,
    f.author && `by ${f.author}`,
    f.variant === 'hide' && 'variant-only hidden',
    f.variant === 'only' && 'variant-only',
    f.wi_type,
    f.wi_state,
    f.hide.length && `${f.hide.length} column${f.hide.length > 1 ? 's' : ''} hidden`,
  ].filter(Boolean);
}

function renderHead(tab) {
  const box = $(`#filters-${tab}`);
  const n = activeCount(F[tab]);
  box.querySelector('.fcount').textContent = n ? String(n) : '';
  box.querySelector('.fsummary').textContent = summary(tab).join(' · ');
  box.querySelector('.fclear').hidden = !n;
}

function renderFilters(tab) {
  const box = $(`#filters-${tab}`);
  const f = F[tab];
  const open = box.querySelector('.fpanel') ? !box.querySelector('.fpanel').hidden : false;
  const opts = (list, cur, blank) =>
    (blank != null ? `<option value="">${esc(blank)}</option>` : '') +
    list.map(([v, l]) => `<option value="${esc(v)}"${v === cur ? ' selected' : ''}>${esc(l)}</option>`).join('');
  const tg = targets(tab).map((t) => [t.name, t.label]);
  if (!f.has.length) f.has.push(['gap', '']);
  const rows = f.has
    .map(
      ([w, b], i) => `<div class="cond" data-i="${i}">
        <select data-c="w" aria-label="Status">${opts(WORDS, w)}</select>
        <select data-c="b" aria-label="Branch or environment">${opts(tg, b, 'any branch or environment…')}</select>
        <button class="rm" data-rm="${i}" title="Remove this condition" aria-label="Remove">×</button>
      </div>`,
    )
    .join('');
  const pick = (k, list, blank) => `<select data-k="${k}">${opts(list.map((x) => [x, x]), f[k], blank)}</select>`;
  const cols =
    tab === 'matrix'
      ? `<div class="frow"><label>Columns</label><div class="cols">${tg
          .map(([v, l]) => `<label><input type="checkbox" data-col="${esc(v)}"${f.hide.includes(v) ? '' : ' checked'}> ${esc(l)}</label>`)
          .join('')}</div></div>`
      : '';
  box.innerHTML = `
    <div class="fhead">
      <button class="ftoggle" aria-expanded="${open}">Filters <span class="fcount"></span></button>
      <span class="fsummary"></span>
      <button class="fclear" title="Remove every filter">Clear filters</button>
    </div>
    <div class="fpanel"${open ? '' : ' hidden'}>
      <div class="frow"><label>Status</label><div class="conds">${rows}<button class="add" title="Every condition must hold">+ condition</button></div></div>
      <div class="frow"><label>Last change</label><input type="date" data-k="since" value="${esc(f.since)}" aria-label="Since"><span>to</span><input type="date" data-k="before" value="${esc(f.before)}" aria-label="Until"></div>
      <div class="frow"><label>Author</label><input data-k="author" list="authors" value="${esc(f.author)}" placeholder="Part of a name"></div>
      <div class="frow"><label>Variant only</label><select data-k="variant">${opts(
        [
          ['hide', 'hide'],
          ['only', 'only these'],
        ],
        f.variant,
        'show',
      )}</select></div>
      ${facets.types.length || facets.states.length ? `<div class="frow"><label>Work item</label>${pick('wi_type', facets.types, 'any type')}${pick('wi_state', facets.states, 'any state')}</div>` : ''}
      ${cols}
    </div>`;
  renderHead(tab);
}

let filterTimer;
function applyFilters(tab, now) {
  renderHead(tab);
  writeHash();
  clearTimeout(filterTimer);
  filterTimer = setTimeout(tab === 'matrix' ? loadMatrix : runSearch, now ? 0 : 250);
}

for (const tab of ['search', 'matrix']) {
  const box = $(`#filters-${tab}`);
  box.addEventListener('click', (e) => {
    const f = F[tab];
    if (e.target.closest('.ftoggle')) {
      const p = box.querySelector('.fpanel');
      p.hidden = !p.hidden;
      box.querySelector('.ftoggle').setAttribute('aria-expanded', !p.hidden);
    } else if (e.target.closest('.add')) {
      f.has.push(['gap', '']);
      renderFilters(tab);
    } else if (e.target.closest('[data-rm]')) {
      f.has.splice(+e.target.closest('[data-rm]').dataset.rm, 1);
      renderFilters(tab);
      applyFilters(tab, true);
    } else if (e.target.closest('.fclear')) {
      F[tab] = blankFilter();
      renderFilters(tab);
      applyFilters(tab, true);
    }
  });
  const onEdit = (e) => {
    const f = F[tab];
    const t = e.target;
    if (t.dataset.k) f[t.dataset.k] = t.value.trim();
    else if (t.dataset.c) f.has[+t.closest('.cond').dataset.i][t.dataset.c === 'w' ? 0 : 1] = t.value;
    else if (t.dataset.col) f.hide = t.checked ? f.hide.filter((c) => c !== t.dataset.col) : [...f.hide, t.dataset.col];
    else return;
    applyFilters(tab, e.type === 'change');
  };
  box.addEventListener('change', onEdit);
  box.addEventListener('input', (e) => e.target.dataset.k === 'author' && onEdit(e));
}

async function loadFacets() {
  try {
    facets = await api(`/api/facets?repo=${encodeURIComponent($('#repo').value)}`);
  } catch {
    facets = { authors: [], types: [], states: [] };
  }
  $('#authors').innerHTML = facets.authors.map((a) => `<option value="${esc(a)}">`).join('');
  renderFilters('search');
  renderFilters('matrix');
}

function writeHash() {
  const on = document.querySelector('nav button.on')?.dataset.tab || 'search';
  if (on !== 'search' && on !== 'matrix') return history.replaceState(null, '', `#${on}`);
  const p = filterParams(on);
  if (on === 'search' && $('#q').value.trim()) p.set('q', $('#q').value.trim());
  if (on === 'matrix') {
    if ($('#mq').value.trim()) p.set('q', $('#mq').value.trim());
    if ($('#missing').checked) p.set('missing', '1');
    if (F.matrix.hide.length) p.set('hide', F.matrix.hide.join(','));
  }
  if ($('#repo').value) p.set('repo', $('#repo').value);
  const s = p.toString();
  history.replaceState(null, '', `#${on}${s ? '?' + s : ''}`);
}

// Restores a bookmarked view: the tab, its text and filters, and the repo.
function readHash() {
  const [tab, qs] = location.hash.slice(1).split('?');
  if (!tab) return;
  const p = new URLSearchParams(qs || '');
  if (tab === 'search' || tab === 'matrix') {
    const f = blankFilter();
    f.has = (p.get('has') || '').split(',').filter((c) => c.includes('@')).map((c) => [c.slice(0, c.indexOf('@')), c.slice(c.indexOf('@') + 1)]);
    for (const k of FIELDS) f[k] = p.get(k) || '';
    f.hide = (p.get('hide') || '').split(',').filter(Boolean);
    F[tab] = f;
    renderFilters(tab);
    if (tab === 'search') $('#q').value = p.get('q') || '';
    else {
      $('#mq').value = p.get('q') || '';
      $('#missing').checked = p.get('missing') === '1';
    }
    if (p.get('repo') && repos.some((r) => r.name === p.get('repo'))) {
      $('#repo').value = p.get('repo');
      fillBranches();
    }
  }
  showTab(tab);
  if (tab === 'search') runSearch();
}

// --- search ---
let searchTimer;
$('#q').addEventListener('input', () => {
  clearTimeout(searchTimer);
  searchTimer = setTimeout(() => {
    runSearch();
    writeHash();
  }, 180);
});
const SEARCH_LIMIT = 50;
async function runSearch() {
  const q = $('#q').value.trim();
  const count = $('#search-count');
  count.hidden = true;
  if (!q && !activeCount(F.search)) return ($('#results').innerHTML = '');
  try {
    const p = filterParams('search');
    p.set('q', q);
    p.set('repo', $('#repo').value);
    p.set('limit', SEARCH_LIMIT);
    const res = await api(`/api/search?${p}`);
    $('#results').innerHTML = res.length ? res.map(card).join('') : '<p class="empty">Nothing found.</p>';
    count.hidden = !res.length;
    count.textContent = res.length >= SEARCH_LIMIT ? `The first ${res.length} results: narrow the search or filters for the rest.` : `${res.length} result${res.length > 1 ? 's' : ''}`;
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
    <h4>Branches</h4>${chipRow(branchesOf(c.presence)) || '<p class="hint">On no tracked branch.</p>'}
    ${envsOf(c.presence).length ? `<h4>Environments</h4>${chipRow(envsOf(c.presence))}` : ''}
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
  matrixTimer = setTimeout(() => {
    loadMatrix();
    writeHash();
  }, 200);
});
$('#missing').addEventListener('change', () => {
  loadMatrix();
  writeHash();
});
async function loadMatrix() {
  const repo = $('#repo').value || (repos[0] && repos[0].name);
  if (!repo) return;
  try {
    const p = filterParams('matrix');
    p.set('repo', repo);
    p.set('missing', $('#missing').checked);
    p.set('q', $('#mq').value);
    const m = await api(`/api/matrix?${p}`);
    const env = (i) => m.kinds && m.kinds[i] === 'env';
    // Hidden columns are left out here; the server still checks conditions on them.
    const shown = m.branches.map((b, i) => i).filter((i) => !F.matrix.hide.includes(m.branches[i]));
    const count = $('#matrix-count');
    count.hidden = false;
    count.textContent = m.total > m.rows.length ? `The newest ${m.rows.length} of ${m.total} changes` : `${m.total} change${m.total === 1 ? '' : 's'}`;
    // Environments come after the branches; when any are shown, a header row groups the two and a rule splits them.
    const nEnv = shown.filter(env).length;
    const nBr = shown.length - nEnv;
    const firstEnv = shown.find(env);
    const first = (i) => (i === firstEnv ? ' first' : '');
    const groups = nEnv
      ? `<tr class="groups"><th colspan="2"></th>${nBr ? `<th colspan="${nBr}">branches</th>` : ''}<th colspan="${nEnv}" class="env first">environments</th></tr>`
      : '';
    $('#matrix').innerHTML = `<table><thead>${groups}<tr><th>change</th><th>title</th>${shown
      .map((i) => [m.branches[i], i])
      .map(([b, i]) => `<th title="${esc(b)}${env(i) ? ' (environment)' : ''}" class="${env(i) ? 'env' : ''}${first(i)}">${esc(env(i) ? b : shortBranch(b))}</th>`)
      .join('')}</tr></thead><tbody>${m.rows
      .map(
        (r) => `<tr data-id="${r.id}"><td class="key">${esc(r.key)}</td><td class="title" title="${esc(r.title)}">${esc(r.title)}</td>${shown
          .map((i) => [r.cells[i], i])
          .map(([s, i]) => `<td class="cell ${s}${env(i) ? ' env' : ''}${first(i)}" title="${WORD[s]}">${MARK[s]}</td>`)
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
let compared = false;
$('#btn-swap').addEventListener('click', () => {
  const [s, d] = [$('#src').value, $('#dst').value];
  $('#src').value = d;
  $('#dst').value = s;
  if (compared) runCompare();
});
$('#btn-compare').addEventListener('click', runCompare);
async function runCompare() {
  compared = true;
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
}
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
  loadFacets();
  writeHash();
  runSearch();
  if (!$('#tab-matrix').hidden) loadMatrix();
});

// The job bar: the latest step with a spinner while a job runs, then done or failed. It opens to the step log, which
// the server keeps for this job and the ones before it. Hiding it lasts until the next job starts.
let lastJob = null;
const clock = (t) => new Date(t * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
const secs = (n) => (n < 60 ? `${n}s` : `${Math.floor(n / 60)}m ${n % 60}s`);
function renderJob(job) {
  lastJob = job;
  const box = $('#job');
  const hidden = localStorage.getItem('atlas.job.hidden') === String(job.started);
  box.hidden = !job.message || (!job.running && hidden);
  box.className = job.running ? 'running' : job.ok ? 'ok' : 'err';
  $('#job-msg').textContent = job.message;
  const took = job.running ? Math.max(0, Math.round(Date.now() / 1000) - job.started) : job.ended - job.started;
  $('#job-time').textContent = job.started ? (job.running ? secs(took) : `took ${secs(took)}`) : '';
  $('#job-close').hidden = job.running;
  const log = $('#job-log');
  const atEnd = log.scrollTop + log.clientHeight >= log.scrollHeight - 4;
  log.innerHTML = (job.log || [])
    .map((l) => `<li class="lvl-${esc(l.level)}"><time>${clock(l.time)}</time><span class="k">${esc(l.kind)}</span>${esc(l.message)}</li>`)
    .join('');
  if (atEnd) log.scrollTop = log.scrollHeight;
}
$('#job-toggle').addEventListener('click', () => {
  const open = $('#job-log').hidden;
  $('#job-log').hidden = !open;
  $('#job-toggle').setAttribute('aria-expanded', open);
  if (open) $('#job-log').scrollTop = $('#job-log').scrollHeight;
});
$('#job-close').addEventListener('click', () => {
  if (lastJob) localStorage.setItem('atlas.job.hidden', String(lastJob.started));
  $('#job').hidden = true;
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
      renderJob(s.job);
      renderUpdate(s);
      if (!s.job.running) break;
      await new Promise((r) => setTimeout(r, 1500));
    }
    await loadRepos();
  } finally {
    polling = false;
  }
}
// The update banner: a newer release the server's daily check found, and installing it from here.
function renderUpdate(s) {
  const u = s.update || {};
  const rel = u.available;
  const box = $('#update');
  box.hidden = !rel || (!u.installed && localStorage.getItem('atlas.update.hidden') === rel.version);
  if (box.hidden) return;
  box.className = u.error ? 'err' : u.installed ? 'ok' : '';
  $('#update-msg').textContent = u.installed
    ? `Atlas ${u.installed} is installed. Restart atlas serve (and agents' atlas mcp) to use it.`
    : u.running
      ? `Installing Atlas ${rel.version}…`
      : u.error
        ? `Updating to ${rel.version} failed: ${u.error}`
        : `Atlas ${rel.version} is out. You have ${s.version}.`;
  $('#update-notes pre').textContent = rel.notes || '';
  $('#update-notes').hidden = !rel.notes || !!u.installed;
  $('#update-go').hidden = !!u.installed;
  $('#update-go').disabled = !!u.running;
  $('#update-go').textContent = u.error ? 'Try again' : 'Update';
}
$('#update-go').addEventListener('click', async () => {
  $('#update-go').disabled = true;
  $('#update-msg').textContent = 'Downloading and checking the new release…';
  await api('/api/update', { method: 'POST' }).catch(() => {});
  pollJob();
});
$('#update-hide').addEventListener('click', async () => {
  const s = await api('/api/status');
  if (s.update && s.update.available) localStorage.setItem('atlas.update.hidden', s.update.available.version);
  $('#update').hidden = true;
});
// The daily check runs while the page is open: look again now and then.
setInterval(pollJob, 10 * 60 * 1000);

$('#btn-index').addEventListener('click', async () => {
  await api('/api/index?fetch=true', { method: 'POST' });
  pollJob();
});
$('#btn-import').addEventListener('click', () => $('#csv').click());
$('#csv').addEventListener('change', async () => {
  const file = $('#csv').files[0];
  if (!file) return;
  const repo = $('#repo').value || (repos[0] && repos[0].name);
  const body = await file.text();
  $('#csv').value = '';
  const sent = api(`/api/import?repo=${encodeURIComponent(repo)}`, { method: 'POST', body });
  setTimeout(pollJob, 100);
  // The outcome, or why it was refused, lands in the job log.
  await sent.catch(() => {});
  await pollJob();
  runSearch();
});
$('#btn-enrich').addEventListener('click', async () => {
  await api('/api/enrich?limit=200', { method: 'POST' });
  pollJob();
});

// --- settings ---
// The TOML text is the one source of truth: visual edits go through the server, which rewrites the draft without
// losing comments, and land in the editor unsaved. Save writes atlas.toml and the server puts it in force.
const set = { loaded: false, base: '', check: null, good: null, repo: 0, timer: 0, seq: 0, open: new Set() };
const ed = $('#toml');

const ago = (t) => {
  const s = Date.now() / 1000 - t;
  const [n, u] = s < 3600 ? [s / 60, 'min'] : s < 86400 ? [s / 3600, 'h'] : s < 86400 * 60 ? [s / 86400, 'd'] : [s / 86400 / 30, 'mo'];
  return `${Math.max(1, Math.floor(n))} ${u} ago`;
};

async function loadSettings(force) {
  if (set.loaded && !force) return;
  try {
    const s = await api('/api/settings');
    set.base = s.text;
    set.loaded = true;
    $('#set-path').textContent = s.path;
    ed.value = s.text;
    setCheck(s.check);
    paint();
  } catch (e) {
    message('err', e.message);
  }
}

function message(kind, text) {
  const m = $('#set-msg');
  m.hidden = !text;
  m.className = kind;
  m.textContent = text || '';
}

// --- the TOML editor: a transparent textarea over a highlighted copy of its text ---
function hlValue(s) {
  let out = '';
  let i = 0;
  while (i < s.length) {
    const c = s[i];
    const rest = s.slice(i);
    let m;
    if (c === '#') return out + `<span class="t-com">${esc(rest)}</span>`;
    if (c === '"' || c === "'") {
      let j = i + 1;
      while (j < s.length && s[j] !== c) j += c === '"' && s[j] === '\\' ? 2 : 1;
      out += `<span class="t-str">${esc(s.slice(i, j + 1))}</span>`;
      i = j + 1;
    } else if ((m = rest.match(/^(true|false|[+-]?\d[\d_]*(\.\d+)?)\b/))) {
      out += `<span class="t-num">${esc(m[0])}</span>`;
      i += m[0].length;
    } else if ('[]{},='.includes(c)) {
      out += `<span class="t-pun">${esc(c)}</span>`;
      i++;
    } else {
      out += esc(c);
      i++;
    }
  }
  return out;
}
function hlLine(line) {
  let m = line.match(/^(\s*)(\[\[?[^\]#]*\]\]?)(.*)$/);
  if (m) return esc(m[1]) + `<span class="t-tbl">${esc(m[2])}</span>` + hlValue(m[3]);
  m = line.match(/^(\s*)([A-Za-z0-9_.-]+)(\s*=)(.*)$/);
  if (m) return esc(m[1]) + `<span class="t-key">${esc(m[2])}</span>` + hlValue(m[3] + m[4]);
  return hlValue(line);
}
function paint() {
  const lines = ed.value.split('\n');
  $('#hl').innerHTML = lines.map(hlLine).join('\n') + '\n';
  const bad = set.check && set.check.error && set.check.error.line;
  $('#gutter').innerHTML = lines.map((_, i) => (i + 1 === bad ? `<span class="err">${i + 1}</span>` : i + 1)).join('\n');
  const dirty = ed.value !== set.base;
  $('#set-state').textContent = dirty ? '● unsaved changes' : 'saved';
  $('#set-state').classList.toggle('dirty', dirty);
  $('#set-save').disabled = !dirty;
  $('#set-revert').disabled = !dirty;
}
ed.addEventListener('input', () => {
  paint();
  clearTimeout(set.timer);
  set.timer = setTimeout(recheck, 350);
});
ed.addEventListener('keydown', (e) => {
  if (e.key === 'Tab' && !e.ctrlKey && !e.altKey) {
    e.preventDefault();
    document.execCommand('insertText', false, '  ');
  }
});
async function recheck() {
  const seq = ++set.seq;
  try {
    const c = await api('/api/settings/check', { method: 'POST', json: { text: ed.value } });
    if (seq === set.seq) setCheck(c);
  } catch (e) {
    message('err', e.message);
  }
}

// --- the visual side, drawn from the last check of the draft ---
function setCheck(c) {
  set.check = c;
  if (c.repos.length) set.good = c;
  const g = set.good;
  if (g && set.repo >= g.repos.length) set.repo = 0;
  const warnings = g ? g.repos.flatMap((r) => r.warnings.map((w) => (g.repos.length > 1 ? `${r.name}: ${w}` : w))) : [];
  if (c.error) message('err', (c.error.line ? `Line ${c.error.line}: ` : '') + c.error.message);
  else if (warnings.length) message('warn', warnings.join('\n'));
  else message('', '');
  // A draft that does not parse cannot be edited visually; the last good one stays in view.
  $('#set-visual').classList.toggle('off', !c.repos.length);
  paint();
  renderVisual();
}

function renderVisual() {
  const g = set.good;
  if (!g || !g.repos.length) return;
  $('#set-repo-row').hidden = g.repos.length < 2;
  $('#set-repo').innerHTML = g.repos.map((r, i) => `<option value="${i}">${esc(r.name)}</option>`).join('');
  $('#set-repo').value = set.repo;
  const r = g.repos[set.repo];

  $('#set-patterns').innerHTML =
    r.patterns
      .map((p, i) => {
        const names = r.refs.filter((x) => x.pattern === i).map((x) => x.name);
        const open = set.open.has(p.pattern) && names.length;
        return `<div class="item"><code class="grow">${esc(p.pattern)}</code>
          <button class="n${p.count ? '' : ' none'}" data-toggle="${esc(p.pattern)}" title="Show the branches it matches">${p.count} ${p.count === 1 ? 'branch' : 'branches'}</button>
          <button class="rm" data-op="remove_pattern" data-index="${i}" title="Stop tracking what this pattern matches">×</button></div>
          ${open ? `<div class="matched">${names.map(esc).join('\n')}</div>` : ''}`;
      })
      .join('') || '<p class="hint">No branch is tracked yet. Track one below.</p>';

  renderRefs();

  const tracked = r.refs.filter((x) => x.pattern !== null).map((x) => x.name).sort();
  $('#set-twins').innerHTML =
    r.twins
      .map((t, i) => `<div class="item"><code class="grow">${esc(t[0])} <span class="t-pun">+</span> ${esc(t[1])}</code>
        <button class="rm" data-op="remove_twin" data-index="${i}" title="Remove this pair">×</button></div>`)
      .join('') || '<p class="hint">No twin pairs.</p>';
  for (const [id, pick] of [['#twin-a', 0], ['#twin-b', 1]]) {
    const cur = $(id).value;
    $(id).innerHTML = tracked.map((b) => `<option>${esc(b)}</option>`).join('');
    $(id).value = tracked.includes(cur) ? cur : tracked[pick] || '';
  }

  $('#set-envs').innerHTML =
    r.environments
      .map((e, i) => `<div class="item"><code>${esc(e.name)}</code><span class="grow n">→ ${esc(e.ref)}</span>
        <span class="${e.resolves ? 'direct' : 'missing'}" title="${e.resolves ? 'resolves to a commit' : 'does not resolve'}">${e.resolves ? '✓' : '✗'}</span>
        <button class="rm" data-op="remove_environment" data-index="${i}" title="Remove this environment">×</button></div>`)
      .join('') || '<p class="hint">No environments.</p>';
  $('#env-refs').innerHTML = tracked.map((b) => `<option value="${esc(b)}">`).join('');
}

function renderRefs() {
  const g = set.good;
  if (!g) return;
  const r = g.repos[set.repo];
  const words = $('#set-filter').value.toLowerCase().split(/\s+/).filter(Boolean);
  const only = $('#set-untracked').checked;
  const hits = r.refs.filter((x) => (!only || x.pattern === null) && words.every((w) => x.name.toLowerCase().includes(w)));
  const shown = hits.slice(0, 150);
  $('#set-refs').innerHTML =
    shown
      .map((x) => {
        let act;
        if (x.pattern === null) act = `<button data-op="track_branch" data-branch="${esc(x.name)}">Track</button>`;
        else if (r.patterns[x.pattern].count === 1)
          act = `<button class="rm" data-op="remove_pattern" data-index="${x.pattern}" title="Remove its pattern ${esc(r.patterns[x.pattern].pattern)}">Untrack</button>`;
        else act = `<span class="via" title="Tracked by ${esc(r.patterns[x.pattern].pattern)}, which matches more branches: edit it in the TOML">via ${esc(r.patterns[x.pattern].pattern)}</span>`;
        return `<div class="item"><code class="grow">${esc(x.name)}</code><span class="ago">${x.time ? ago(x.time) : ''}</span>${act}</div>`;
      })
      .join('') +
    (hits.length > shown.length ? `<p class="hint">${hits.length - shown.length} more: filter to narrow.</p>` : '') +
    (hits.length ? '' : '<p class="hint">No branch matches.</p>');
}

async function edit(op) {
  try {
    const r = await api('/api/settings/edit', { method: 'POST', json: { text: ed.value, edit: { repo: set.repo, ...op } } });
    ed.value = r.text;
    setCheck(r.check);
  } catch (e) {
    message('err', e.message);
  }
}
$('#set-visual').addEventListener('click', (e) => {
  const t = e.target.closest('[data-toggle]');
  if (t) {
    const p = t.dataset.toggle;
    set.open.has(p) ? set.open.delete(p) : set.open.add(p);
    return renderVisual();
  }
  const b = e.target.closest('button[data-op]');
  if (!b) return;
  const op = { op: b.dataset.op };
  if (b.dataset.index !== undefined) op.index = +b.dataset.index;
  if (b.dataset.branch !== undefined) op.branch = b.dataset.branch;
  edit(op);
});
$('#set-repo').addEventListener('change', () => {
  set.repo = +$('#set-repo').value;
  renderVisual();
});
$('#set-filter').addEventListener('input', renderRefs);
$('#set-untracked').addEventListener('change', renderRefs);

$('#twin-check').addEventListener('click', async () => {
  const v = $('#twin-verdict');
  v.hidden = false;
  v.className = 'hint';
  v.textContent = 'Checking…';
  try {
    const path = set.good.repos[set.repo].path;
    const r = await api('/api/settings/relation', { method: 'POST', json: { path, a: $('#twin-a').value, b: $('#twin-b').value } });
    v.className = `hint verdict-${r.verdict}`;
    v.textContent = r.text;
  } catch (e) {
    v.textContent = e.message;
  }
});
$('#twin-add').addEventListener('click', () => edit({ op: 'add_twin', variant: $('#twin-a').value, base: $('#twin-b').value }));
$('#env-add').addEventListener('click', async () => {
  await edit({ op: 'add_environment', name: $('#env-name').value, git_ref: $('#env-ref').value });
  if (!$('#set-msg').classList.contains('err')) $('#env-name').value = $('#env-ref').value = '';
});

async function saveSettings() {
  if (ed.value === set.base) return;
  const text = ed.value;
  try {
    const r = await api('/api/settings', { method: 'POST', json: { text, base: set.base } });
    set.base = text;
    setCheck(r.check);
    if (r.url) {
      message('ok', `Saved. Atlas moves to ${r.url}…`);
      return setTimeout(() => (location.href = `${r.url}/#settings`), 900);
    }
    message('ok', r.indexing ? 'Saved and in force. Indexing the branches it tracks now…' : 'Saved and in force. A job is running: press Fetch & index when it is done.');
    pollJob();
  } catch (e) {
    message('err', `Not saved: ${e.message}`);
  }
}
$('#set-save').addEventListener('click', saveSettings);
$('#set-revert').addEventListener('click', () => {
  $('#twin-verdict').hidden = true;
  loadSettings(true);
});
document.addEventListener('keydown', (e) => {
  if ((e.ctrlKey || e.metaKey) && e.key === 's' && !$('#tab-settings').hidden) {
    e.preventDefault();
    saveSettings();
  }
});
window.addEventListener('beforeunload', (e) => {
  if (set.loaded && ed.value !== set.base) e.preventDefault();
});

loadRepos()
  .then(loadFacets)
  .then(readHash)
  .then(pollJob);
// After a save that moved Atlas to another port, come back to Settings.
if (location.hash === '#settings') {
  history.replaceState(null, '', '/');
  document.querySelector('nav button[data-tab=settings]').click();
}
