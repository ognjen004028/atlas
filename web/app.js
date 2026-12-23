const $ = (s) => document.querySelector(s);
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const WORD = { direct: 'on it', cp: 'copied', partial: 'partly', missing: 'missing', na: 'not expected (variant only)' };
const date = (t) => (t ? new Date(t * 1000).toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year: 'numeric' }) : '');
const plural = (n, one, many) => `${n} ${n === 1 ? one : many}`;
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

// The search's words, marked where they show on a result. A word counts when it starts with a search word
// (`jwt` in JwtSigner) or is another form of it (handle, handles, handled, handling), never just when it shares
// the first letters (`legacy` does not mark `legal`). Two-letter words count only whole, and a long sha also marks
// the 8 characters a card shows.
let HL = [];
const SUFFIXES = ['ications', 'ication', 'ations', 'ation', 'ings', 'ing', 'ions', 'ion', 'ies', 'ied', 'ers', 'er', 'ed', 'es', 'ly', 's', 'y'];
function base(w) {
  for (const x of SUFFIXES)
    if (w.endsWith(x) && w.length - x.length >= 4) {
      w = w.slice(0, -x.length);
      break;
    }
  return w.length > 4 && w.endsWith('e') ? w.slice(0, -1) : w;
}
function setHighlight(q) {
  HL = [...new Set(q.split(/[^\p{L}\p{N}]+/u).filter((t) => [...t].length >= 2).map((t) => t.toLowerCase()))].map((t) => ({
    t,
    base: base(t),
    sha: /^[0-9a-f]{9,40}$/.test(t),
  }));
}
const isHit = (word) => {
  const w = word.toLowerCase();
  return HL.some(({ t, base: b, sha }) =>
    t.length < 3 ? w === t : w.startsWith(t) || (w.length >= 4 && base(w) === b) || (sha && w.length >= 7 && t.startsWith(w)),
  );
};
function hl(text) {
  const s = String(text ?? '');
  if (!HL.length) return esc(s);
  let out = '';
  let i = 0;
  for (const m of s.matchAll(/[\p{L}\p{N}]+/gu)) {
    if (!isHit(m[0])) continue;
    out += esc(s.slice(i, m.index)) + `<mark>${esc(m[0])}</mark>`;
    i = m.index + m[0].length;
  }
  return out + esc(s.slice(i));
}

// A short label that may be cut with an ellipsis is marked whole, so the mark still shows when the match is cut off.
const hlWhole = (text) => (hl(text) === esc(text) ? esc(text) : `<mark>${esc(text)}</mark>`);

function shortBranch(b) {
  return b.replace(/^[^/]+\/(release\/)?/, '');
}

// A change's key as people say it: a short sha, "PR 4021" or "#15514".
function keyLabel(key) {
  const [kind, rest] = [key.slice(0, key.indexOf(':')), key.slice(key.indexOf(':') + 1)];
  if (kind === 'c') return rest.slice(0, 8);
  if (kind === 'pr') return 'PR ' + rest;
  if (kind === 'wi') return '#' + rest;
  return key;
}

const branchesOf = (presence) => presence.filter((p) => p.kind !== 'env');
const envsOf = (presence) => presence.filter((p) => p.kind === 'env');
const isOn = (p) => p.status === 'direct' || p.status === 'cp';
const remoteOf = (b) => b.slice(0, b.indexOf('/'));

// Branches in tracked order, cut into runs by remote, then environments: [[label, [presence…]], …].
// A label is shown only when there is more than one remote, so a one-remote repo reads as a plain list.
function groupsOf(presence) {
  const out = [];
  for (const p of branchesOf(presence)) {
    const r = remoteOf(p.branch);
    if (!out.length || out[out.length - 1][0] !== r) out.push([r, []]);
    out[out.length - 1][1].push(p);
  }
  if (out.length === 1) out[0][0] = '';
  const envs = envsOf(presence);
  if (envs.length) out.push(['environments', envs]);
  return out;
}

function placeName(p) {
  return p.kind === 'env' ? p.branch : shortBranch(p.branch);
}
function placeNote(p) {
  return p.status === 'cp' ? 'copied' : p.status === 'partial' ? 'partly' : '';
}

// Every tracked branch by name: mint with a check where the change is, plain grey where it is not.
function nameLine(presence) {
  const item = (p) => {
    const note = placeNote(p);
    const cls = isOn(p) || p.status === 'partial' ? 'on' : p.status === 'na' ? 'na' : 'off';
    return `<span class="${cls}" title="${esc(p.branch)}: ${WORD[p.status]}">${cls === 'on' ? '✓ ' : ''}${hl(placeName(p))}${note ? `<span class="note">${note}</span>` : ''}</span>`;
  };
  const groups = groupsOf(presence);
  const labelled = groups.some(([label]) => label);
  const html = groups
    .map(([label, list]) => `<div class="gline">${labelled ? `<span class="grp">${hl(label)}</span>` : ''}<div class="gnames">${list.map(item).join('')}</div></div>`)
    .join('');
  return html ? `<div class="names">${html}</div>` : '';
}

// The same answer in one sentence: "On 2 of 9 branches, not in PROD".
function sayWhere(presence) {
  const br = branchesOf(presence).filter((p) => p.status !== 'na');
  const on = br.filter(isOn).length;
  const part = br.filter((p) => p.status === 'partial').length;
  let s = '';
  if (br.length) {
    if (on === br.length) s = br.length === 1 ? 'On its branch' : `On all ${br.length} branches`;
    else if (on) s = `On ${on} of ${plural(br.length, 'branch', 'branches')}`;
    else if (part) s = `Partly on ${part} of ${plural(br.length, 'branch', 'branches')}`;
    else s = 'Not on a tracked branch yet';
    if (on && part) s += `, partly on ${part}`;
  }
  const envs = envsOf(presence).filter((p) => p.status !== 'na');
  if (envs.length) {
    let e;
    if (envs.length > 3) e = `in ${envs.filter(isOn).length} of ${envs.length} environments`;
    else {
      const yes = envs.filter(isOn).map((p) => p.branch);
      const no = envs.filter((p) => !isOn(p)).map((p) => p.branch);
      e = [yes.length && `in ${yes.join(', ')}`, no.length && `not in ${no.join(', ')}`].filter(Boolean).join(', ');
    }
    s = s ? `${s}, ${e}` : e[0].toUpperCase() + e.slice(1);
  }
  return s;
}

const badge = (c) => (c.variant ? ` <span class="badge" title="Not expected on the second line of a twin pair">${esc(c.variant_label || 'variant only')}</span>` : '');

function wiLine(w) {
  if (!w.title) return '';
  const info = [w.type, w.state].filter(Boolean).join(', ');
  return `<div class="wi">${hl('#' + w.id)} ${hl(w.title)}${info ? ` <span>${esc(info)}</span>` : ''}</div>`;
}

function card(c) {
  const ids = [...c.work_items.map((w) => '#' + w.id), ...c.prs.map((p) => 'PR ' + p.id)];
  const meta = [esc(c.repo), ...(ids.length ? ids : [keyLabel(c.key)]).map((x) => `<span class="mono">${hl(x)}</span>`), date(c.last_time), plural(c.file_count, 'file', 'files')];
  return `<div class="card lit" data-id="${c.id}">
    <div class="card-head"><h3>${hl(c.title)}${badge(c)}</h3><span class="say">${esc(sayWhere(c.presence))}</span></div>
    <div class="meta">${meta.map((m) => `<span>${m}</span>`).join('')}</div>
    ${c.work_items.map(wiLine).join('')}
    ${c.summary ? `<p class="summary">${hl(c.summary)}</p>` : ''}
    ${nameLine(c.presence)}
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
const blankFilter = () => ({ has: [], since: '', before: '', author: '', variant: '', wi_type: '', wi_state: '', hide: [], sort: '' });
// The orders each tab offers, its default first (sent as no sort at all). Search ranks by match; the matrix has no
// ranking, so it starts with the newest.
const SORTS = {
  search: [['', 'Best match'], ['newest', 'Newest first'], ['oldest', 'Oldest first'], ['title', 'Title A to Z'], ['missing', 'Most missing']],
  matrix: [['', 'Newest first'], ['oldest', 'Oldest first'], ['title', 'Title A to Z'], ['missing', 'Most missing']],
};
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
  if (f.sort) p.set('sort', f.sort);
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
  box.querySelector('.fsummary').textContent = summary(tab).join(', ');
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
      <select class="fsort" data-sort aria-label="Sort by" title="Sort by">${opts(SORTS[tab], f.sort)}</select>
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
      F[tab] = { ...blankFilter(), sort: f.sort };
      renderFilters(tab);
      applyFilters(tab, true);
    }
  });
  const onEdit = (e) => {
    const f = F[tab];
    const t = e.target;
    if ('sort' in t.dataset) f.sort = t.value;
    else if (t.dataset.k) f[t.dataset.k] = t.value.trim();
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
  if (!tab) return runSearch();
  const p = new URLSearchParams(qs || '');
  if (tab === 'search' || tab === 'matrix') {
    const f = blankFilter();
    f.has = (p.get('has') || '').split(',').filter((c) => c.includes('@')).map((c) => [c.slice(0, c.indexOf('@')), c.slice(c.indexOf('@') + 1)]);
    for (const k of FIELDS) f[k] = p.get(k) || '';
    f.hide = (p.get('hide') || '').split(',').filter(Boolean);
    f.sort = SORTS[tab].some(([v]) => v && v === p.get('sort')) ? p.get('sort') : '';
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
  if (nothingAsked()) return showLatest();
  try {
    const p = filterParams('search');
    p.set('q', q);
    p.set('repo', $('#repo').value);
    p.set('limit', SEARCH_LIMIT);
    const res = await api(`/api/search?${p}`);
    setHighlight(q);
    $('#results').innerHTML = res.length ? res.map(card).join('') : '<p class="empty">Nothing found.</p>';
    queueLight();
    count.hidden = !res.length;
    count.textContent = res.length >= SEARCH_LIMIT ? `The first ${res.length} results: narrow the search or filters for the rest.` : `${res.length} result${res.length > 1 ? 's' : ''}`;
  } catch (e) {
    $('#results').innerHTML = `<p class="empty">${esc(e.message)}</p>`;
  }
}
const nothingAsked = () => !$('#q').value.trim() && !activeCount(F.search);
// With nothing asked, the newest changes, to have something to look at.
async function showLatest() {
  // An open-ended date counts as a filter, and filters alone list the newest first.
  const p = new URLSearchParams({ q: '', repo: $('#repo').value, since: '2000-01-01', sort: 'newest', limit: 10 });
  const latest = await api(`/api/search?${p}`).catch(() => []);
  if (!nothingAsked()) return;
  setHighlight('');
  $('#results').innerHTML = latest.length ? `<p class="hint lead">The latest changes. Search by what a change does, or by a work item, pull request or commit.</p>${latest.map(card).join('')}` : '';
  queueLight();
}
$('#results').addEventListener('click', (e) => {
  const c = e.target.closest('.card');
  if (c) openChange(c.dataset.id);
});

// The light under the pointer (style.css draws it): in the .lights box the pointer is over, every .lit card gets the
// pointer's place in its own box, once a frame at most. Scrolling moves the cards under a still pointer, so that counts
// as a move too.
const light = { x: -999, y: -999, frame: 0, box: null };
function moveLight() {
  light.frame = 0;
  if (!light.box) return;
  const cards = [...light.box.querySelectorAll('.lit')];
  const boxes = cards.map((c) => c.getBoundingClientRect());
  cards.forEach((c, i) => {
    c.style.setProperty('--x', `${light.x - boxes[i].left}px`);
    c.style.setProperty('--y', `${light.y - boxes[i].top}px`);
  });
}
const queueLight = () => (light.frame ||= requestAnimationFrame(moveLight));
for (const box of document.querySelectorAll('.lights'))
  box.addEventListener('pointermove', (e) => {
    Object.assign(light, { x: e.clientX, y: e.clientY, box });
    queueLight();
  });
window.addEventListener('scroll', queueLight, { passive: true });

// --- detail ---
async function openChange(id) {
  const c = await api(`/api/change/${id}`);
  const links = [
    ...c.work_items.map((w) => (w.url ? `<a href="${esc(w.url)}" target="_blank">#${esc(w.id)}</a>` : '#' + esc(w.id))),
    ...c.prs.map((p) => (p.url ? `<a href="${esc(p.url)}" target="_blank">PR ${esc(p.id)}</a>` : 'PR ' + esc(p.id))),
  ];
  portPlans = c.port || [];
  // The answer first: where it is and where it is not, with the port for each branch that lacks it on that line.
  const portFor = new Map(portPlans.map((p, i) => [p.branch, i]));
  const place = (p) => {
    const cls = isOn(p) || p.status === 'partial' ? 'on' : p.status === 'na' ? 'na' : 'off';
    const note = p.status === 'missing' ? 'missing' : p.status === 'na' ? 'not expected' : placeNote(p);
    const i = portFor.get(p.branch);
    const port = i === undefined ? '' : `<button data-port="${i}" title="${plural(portPlans[i].commits.length, 'commit', 'commits')} to cherry-pick">Port to ${esc(placeName(p))}</button>`;
    return `<div class="place"><span class="${cls}">${cls === 'on' ? '✓ ' : ''}${esc(p.kind === 'env' ? p.branch : p.branch.replace(/^([^/]+\/)release\//, '$1'))}</span>${note ? `<span class="note">${note}</span>` : ''}${port}</div>`;
  };
  const meta = [esc(c.repo), ...(links.length ? links : [`<span class="mono">${esc(keyLabel(c.key))}</span>`])];
  $('#detail-body').innerHTML = `
    <h2>${esc(c.title)}${badge(c)}</h2>
    <div class="meta">${meta.map((m) => `<span>${m}</span>`).join('')}</div>
    <span class="say">${esc(sayWhere(c.presence))}</span>
    <div class="places">${c.presence.map(place).join('')}</div>
    <div id="port-plan"></div>
    ${c.work_items.map(wiLine).join('')}
    ${c.summary ? `<p>${esc(c.summary)}</p>` : ''}
    ${c.keywords ? `<p class="hint">${esc(c.keywords)}</p>` : ''}
    <h4>Commits</h4>
    ${c.commits
      .map(
        (x) => `<div class="commit">
          <code>${x.url ? `<a href="${esc(x.url)}" target="_blank">${x.sha.slice(0, 8)}</a>` : x.sha.slice(0, 8)}</code>
          <span class="sub">${esc(x.subject)}${x.merge ? ' <span class="st">(merge)</span>' : ''}</span>
          <span class="br"><span>${date(x.time)}</span><span>${esc(x.author)}</span><span>${x.branches.map(shortBranch).map(esc).join(', ') || 'not on a tracked branch'}</span></span>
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
    <h4>Port to ${esc(p.branch)}</h4>
    <p class="hint">${plural(p.commits.length - skipped, 'commit', 'commits')}, oldest first, on a new local branch. Nothing is pushed.${
      skipped ? ` ${plural(skipped, 'variant-only commit is', 'variant-only commits are')} commented out.` : ''
    }</p>
    <pre class="script">${esc(p.script)}</pre>
    <div class="row port-actions"><button id="btn-copy-port" data-script="${esc(p.script)}">Copy script</button>
    ${p.url ? `<a href="${esc(p.url)}" target="_blank">Open in porter</a>` : ''}</div>`;
  $('#port-plan').scrollIntoView({ block: 'nearest' });
}
$('#close').addEventListener('click', () => ($('#detail').hidden = true));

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
    setHighlight($('#mq').value.trim());
    const env = (i) => m.kinds && m.kinds[i] === 'env';
    // Hidden columns are left out here; the server still checks conditions on them.
    const shown = m.branches.map((b, i) => i).filter((i) => !F.matrix.hide.includes(m.branches[i]));
    const count = $('#matrix-count');
    count.hidden = false;
    const first = { '': 'The newest', oldest: 'The oldest' }[F.matrix.sort] || 'The first';
    count.textContent = m.total > m.rows.length ? `${first} ${m.rows.length} of ${m.total} changes` : `${m.total} change${m.total === 1 ? '' : 's'}`;
    // Names once in the header, short ("36" for origin/release/release-36), under a word for their remote when there
    // is more than one, then the environments.
    const group = (i) => (env(i) ? 'environments' : remoteOf(m.branches[i]));
    const runs = [];
    for (const i of shown) {
      if (!runs.length || runs[runs.length - 1][0] !== group(i)) runs.push([group(i), []]);
      runs[runs.length - 1][1].push(i);
    }
    const label = {};
    for (const [, cols] of runs) {
      const short = (i) => (env(i) ? m.branches[i] : shortBranch(m.branches[i]).replace(/^release[-_]/i, '') || shortBranch(m.branches[i]));
      const seen = {};
      for (const i of cols) seen[short(i)] = (seen[short(i)] || 0) + 1;
      for (const i of cols) label[i] = seen[short(i)] > 1 ? shortBranch(m.branches[i]) : short(i);
    }
    // Every other group of columns is shaded, so where one remote ends and the next begins shows without a rule.
    const shade = new Set(runs.filter((_, n) => n % 2).flatMap((r) => r[1]));
    const fc = (i) => (shade.has(i) ? ' alt' : '');
    // "Change" spans both header rows when the group row is there, so no empty cell sits above it.
    const two = runs.length > 1;
    const changeHead = `<th colspan="2" class="change"${two ? ' rowspan="2"' : ''}>Change</th>`;
    const groupRow = two ? `<tr class="groups">${changeHead}${runs.map(([g, cols]) => `<th colspan="${cols.length}" class="${fc(cols[0]).trim()}">${hl(g)}</th>`).join('')}</tr>` : '';
    $('#matrix').innerHTML = `<table><thead>${groupRow}<tr${two ? ' class="under"' : ''}>${two ? '' : changeHead}${shown
      .map((i) => `<th class="b${fc(i)}" title="${esc(m.branches[i])}${env(i) ? ' (environment)' : ''}">${hlWhole(label[i])}</th>`)
      .join('')}</tr></thead><tbody>${m.rows
      .map(
        (r) => `<tr data-id="${r.id}"><td class="id">${hl(keyLabel(r.key))}</td><td class="title" title="${esc(r.title)}">${hl(r.title)}</td>${shown
          .map((i) => `<td class="cell${fc(i)}" title="${esc(m.branches[i])}: ${WORD[r.cells[i]]}"><i class="dot ${r.cells[i]}" role="img" aria-label="${esc(m.branches[i])}: ${WORD[r.cells[i]]}"></i></td>`)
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
            <code>${m.sha.slice(0, 8)}</code>
            <span class="sub">${esc(m.subject)}${m.merge ? ' <span class="st">(merge)</span>' : ''}</span>
            <span class="br"><span>${date(m.time)}</span>${m.change ? `<a href="#" data-id="${m.change.id}">${esc(keyLabel(m.change.key))}</a>` : ''}<span class="pick">${esc(m.cherry_pick)}</span></span>
          </div>`;
    const v = r.variant_only || [];
    $('#compare').innerHTML =
      `<p class="hint">${r.missing.length} missing, ${r.already_there} already there under another sha${
        v.length ? `, ${v.length} ${esc(r.variant_label)} not to be ported` : ''
      }.</p>` +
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
    (envs.length ? `<optgroup label="Environments">${envs.map((e) => `<option value="${esc(e.name)}">${esc(e.name)} (${esc(e.note || e.ref)})</option>`).join('')}</optgroup>` : '');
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

// The console row under the header, always there: the latest step with a spinner while a job runs, then whether it
// worked. It opens to the step log, which the server keeps for this job and the ones before it.
const clock = (t) => new Date(t * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
const secs = (n) => (n < 60 ? `${n}s` : `${Math.floor(n / 60)}m ${n % 60}s`);
function renderJob(job) {
  const box = $('#console');
  box.className = job.message ? (job.running ? 'running' : job.ok ? 'ok' : 'err') : '';
  $('#job-msg').textContent = job.message || 'Ready';
  const now = Math.round(Date.now() / 1000);
  const took = job.running ? Math.max(0, now - job.started) : job.ended - job.started;
  $('#job-time').textContent = job.started ? (job.running ? secs(took) : `${clock(job.ended)}, took ${secs(took)}`) : '';
  const log = $('#job-log');
  const atEnd = log.scrollTop + log.clientHeight >= log.scrollHeight - 4;
  log.innerHTML =
    (job.log || []).map((l) => `<li class="lvl-${esc(l.level)}"><time>${clock(l.time)}</time><span class="k">${esc(l.kind)}</span><span class="m">${esc(l.message)}</span></li>`).join('') ||
    '<li class="lvl-info"><span class="m">Nothing has run yet. Fetch and index, Import titles from CSV and Describe log their steps here.</span></li>';
  if (atEnd) log.scrollTop = log.scrollHeight;
}
$('#job-toggle').addEventListener('click', () => {
  const open = $('#job-log').hidden;
  $('#job-log').hidden = !open;
  $('#job-toggle').setAttribute('aria-expanded', String(open));
  if (open) $('#job-log').scrollTop = $('#job-log').scrollHeight;
});

// Panels that drop from the header (the update offer): closed by Esc or a click elsewhere.
function closeDrop(d) {
  d.hidden = true;
  document.querySelector(`[aria-controls="${d.id}"]`)?.setAttribute('aria-expanded', 'false');
}
function toggleDrop(d) {
  const open = d.hidden;
  document.querySelectorAll('.drop').forEach(closeDrop);
  d.hidden = !open;
  document.querySelector(`[aria-controls="${d.id}"]`)?.setAttribute('aria-expanded', String(open));
}
document.addEventListener('click', (e) => {
  for (const d of document.querySelectorAll('.drop:not([hidden])'))
    if (!d.contains(e.target) && !e.target.closest(`[aria-controls="${d.id}"]`)) closeDrop(d);
});

let polling = false;
async function pollJob() {
  if (polling) return;
  polling = true;
  let ran = false;
  try {
    for (;;) {
      const s = await api('/api/status');
      $('#btn-enrich').textContent = s.enrich_pending ? `Describe (${s.enrich_pending})` : 'Describe';
      $('#btn-enrich').disabled = !s.claude;
      renderJob(s.job);
      renderUpdate(s);
      if (!s.job.running) break;
      ran = true;
      await new Promise((r) => setTimeout(r, 1500));
    }
    await loadRepos();
    if (ran && nothingAsked()) showLatest();
  } finally {
    polling = false;
  }
}
// A newer release. The server installs it by itself, and the header then says it is ready: a restart, now or whenever
// Atlas next starts, uses it. Where the server does not install it (your own build, or a failure), the link offers that.
const updateKey = (u) => (u.installed ? `ready ${u.installed}` : u.available ? u.available.version : '');
let restarting = false;
function renderUpdate(s) {
  if (restarting) return;
  const u = s.update || {};
  const rel = u.available;
  const link = $('#update-open');
  link.hidden = !rel || localStorage.getItem('atlas.update.hidden') === updateKey(u);
  if (link.hidden) return closeDrop($('#update'));
  link.textContent = u.installed ? `${u.installed} ready` : u.running ? `Installing ${rel.version}…` : u.error ? 'Update failed' : `${rel.version} available`;
  $('#update').className = 'drop' + (u.error ? ' err' : '');
  $('#update-msg').textContent = u.installed
    ? `Atlas ${u.installed} is installed. It's used the next time Atlas starts.`
    : u.running
      ? `Installing Atlas ${rel.version}…`
      : u.error
        ? `Updating to ${rel.version} failed: ${u.error}`
        : `Atlas ${rel.version} is out. You have ${s.version}.`;
  $('#update-notes').innerHTML = notesHtml(rel.notes);
  $('#update-go').disabled = !!u.running;
  $('#update-go').dataset.does = u.installed ? 'restart' : 'install';
  $('#update-go').textContent = u.installed ? 'Restart now' : u.error ? 'Try again' : 'Update';
}

// Restarts the server into the installed version, waits until that one answers, and loads its page at the same view.
async function restartAtlas() {
  if (set.loaded && ed.value !== set.base) {
    $('#update-msg').textContent = 'You have unsaved settings. Save or revert them, then restart.';
    return;
  }
  const say = (text) => ($('#update-msg').textContent = text);
  const { version, update } = await api('/api/status');
  try {
    await api('/api/restart', { method: 'POST' });
  } catch (e) {
    return say(`Atlas did not restart: ${e.message}`);
  }
  restarting = true;
  $('#update-go').disabled = true;
  say(`Restarting into ${update.installed}…`);
  for (const until = Date.now() + 30000; Date.now() < until; ) {
    await new Promise((r) => setTimeout(r, 400));
    const s = await api('/api/status').catch(() => null);
    if (s && s.version !== version) return location.reload();
  }
  restarting = false;
  $('#update-go').disabled = false;
  say('Atlas has not come back yet. Start it again, then reload this page.');
}
$('#update-open').addEventListener('click', () => toggleDrop($('#update')));
$('#update-go').addEventListener('click', async () => {
  if ($('#update-go').dataset.does === 'restart') return restartAtlas();
  $('#update-go').disabled = true;
  $('#update-msg').textContent = 'Downloading and checking the new release…';
  await api('/api/update', { method: 'POST' }).catch(() => {});
  pollJob();
});
$('#update-hide').addEventListener('click', async () => {
  const s = await api('/api/status');
  if (s.update) localStorage.setItem('atlas.update.hidden', updateKey(s.update));
  closeDrop($('#update'));
  $('#update-open').hidden = true;
});

// --- keyboard ---
// "/" searches, the arrows walk the results or matrix rows, Enter opens one, Esc closes what is open.
const typing = (t) => t.closest('input, textarea, select, [contenteditable]');
function rowsOfTab() {
  if (!$('#tab-search').hidden) return [...document.querySelectorAll('#results .card')];
  if (!$('#tab-matrix').hidden) return [...document.querySelectorAll('#matrix tbody tr')];
  return [];
}
function moveSel(step) {
  const rows = rowsOfTab();
  if (!rows.length) return;
  const at = rows.findIndex((r) => r.classList.contains('sel'));
  const next = rows[Math.max(0, Math.min(rows.length - 1, at < 0 ? 0 : at + step))];
  rows.forEach((r) => r.classList.toggle('sel', r === next));
  next.scrollIntoView({ block: 'nearest' });
  document.activeElement?.blur();
}
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') {
    const open = document.querySelectorAll('.drop:not([hidden])');
    if (open.length) return open.forEach(closeDrop);
    if (!$('#detail').hidden) return ($('#detail').hidden = true);
    return;
  }
  if (e.ctrlKey || e.metaKey || e.altKey || document.body.classList.contains('setup')) return;
  const inSearch = e.target === $('#q') || e.target === $('#mq');
  if (typing(e.target) && !(inSearch && e.key === 'ArrowDown')) return;
  if (e.key === '/') {
    e.preventDefault();
    (!$('#tab-matrix').hidden ? $('#mq') : (showTab('search'), $('#q'))).focus();
  } else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
    if (!rowsOfTab().length) return;
    e.preventDefault();
    moveSel(e.key === 'ArrowDown' ? 1 : -1);
  } else if (e.key === 'Enter') {
    const sel = rowsOfTab().find((r) => r.classList.contains('sel'));
    if (sel) openChange(sel.dataset.id);
  }
});
// The server looks for updates while the page is open: look again now and then.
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
  // The app asks before it closes on a draft.
  if (dirty !== set.told && document.body.classList.contains('app')) {
    set.told = dirty;
    api('/api/app/unsaved', { method: 'POST', json: { unsaved: dirty } }).catch(() => {});
  }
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
  if (c.on_close) $('#set-close').value = c.on_close;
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
  $('#set-repo').hidden = g.repos.length < 2;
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
      .map((e, i) => `<div class="item"><code>${esc(e.name)}</code><span class="grow n" title="${esc(e.ref)}">→ ${esc(e.note || e.ref)}</span>
        <span class="${e.resolves ? 'ok' : 'bad'}" title="${e.resolves ? 'resolves to a commit' : 'does not resolve'}">${e.resolves ? '✓' : '✗'}</span>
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
$('#set-close').addEventListener('change', (e) => edit({ op: 'on_close', value: e.target.value }));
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
    message('ok', r.indexing ? 'Saved and in force. Indexing the branches it tracks now…' : 'Saved and in force. A job is running: press Fetch and index when it is done.');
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

// Once every script is there. The server says on <body> when there is no config yet, or one that does not load.
document.addEventListener('DOMContentLoaded', () => {
  const state = document.body.classList;
  if (state.contains('setup')) return openSetup(false);
  loadRepos()
    .then(loadFacets)
    .then(readHash)
    .then(pollJob);
  // After a save that moved Atlas to another port, come back to Settings.
  if (location.hash === '#settings' || state.contains('broken')) {
    history.replaceState(null, '', '/');
    showTab('settings');
  }
});
