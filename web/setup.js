// First-run setup, and "Add repository" in Settings: pick repositories, pick their branches, then watch the first index
// run. The server suggests and writes the TOML; this page only keeps what was ticked. Uses $, esc and api from app.js.

const su = {
  // Step 1 to 3; 0 while the screen is closed.
  step: 0,
  // Adding to the draft in Settings, rather than setting Atlas up.
  adding: false,
  found: null,
  // path -> repository, in the order ticked.
  picked: new Map(),
  // path -> what `inspect` said of it: { name, path, refs, host, links, on: Set, follow } or { error } or { loading }.
  info: new Map(),
  // The repository whose branches are shown, and whether all of them are.
  repo: '',
  all: false,
  // Jobs asked for while another one runs: [kind, run].
  queue: [],
  // The configured repositories, in the order of the file.
  repos: [],
  envs: [],
};
const post = (path, json) => api(path, { method: 'POST', json });

function say(text, bad) {
  const s = $(`#su-${su.step} .su-say`);
  s.textContent = text ? text[0].toUpperCase() + text.slice(1) : '';
  s.classList.toggle('err', !!bad);
}

function openSetup(adding) {
  Object.assign(su, { adding, found: null, picked: new Map(), info: new Map(), repo: '', all: false });
  document.querySelectorAll('main section').forEach((s) => (s.hidden = s.id !== 'setup'));
  $('#su-title').textContent = adding ? 'Which repositories do you want to add?' : 'Which repositories should Atlas read?';
  $('#su-cancel').hidden = !adding;
  $('#su-history').hidden = adding;
  $('#su-start').textContent = adding ? 'Add to settings' : 'Start indexing';
  $('#su-filter').value = '';
  goTo(1);
  findRepos();
}

function goTo(step) {
  su.step = step;
  for (const n of [1, 2, 3]) $(`#su-${n}`).hidden = n !== step;
  document.querySelectorAll('#setup-steps li').forEach((li, i) => {
    li.className = i + 1 < step ? 'done' : '';
    i + 1 === step ? li.setAttribute('aria-current', 'step') : li.removeAttribute('aria-current');
  });
  say('');
  window.scrollTo(0, 0);
  $(`#su-${step} h2`).focus();
}

// --- 1: repositories ---
async function findRepos() {
  const lead = $('#su-lead');
  lead.className = 'hint busy';
  lead.textContent = 'Looking for git repositories on this computer…';
  $('#su-repos').innerHTML = '';
  try {
    const r = await post('/api/setup/find');
    // A path pasted meanwhile is already in the list.
    const own = (su.found || []).filter((x) => !r.repos.some((y) => y.path === x.path));
    su.found = [...own, ...r.repos];
    lead.textContent = r.repos.length
      ? `Found ${r.repos.length}${r.cut ? ' so far' : ''}, most recently used first. If one is missing, paste its folder path.`
      : 'No repositories found in the usual places. Paste the path of a folder that has one.';
  } catch (e) {
    su.found ||= [];
    lead.textContent = `Searching failed: ${e.message}. Paste the path of a repository instead.`;
  }
  lead.className = 'hint';
  if (su.step === 1) renderRepos();
}

const typedPath = () => {
  const v = $('#su-filter').value.trim().replace(/^["']|["']$/g, '');
  return /^(~|[a-z]:[\\/]|[\\/])/i.test(v) ? v : '';
};
function renderRepos() {
  const words = $('#su-filter').value.toLowerCase().replace(/["']/g, '').split(/\s+/).filter(Boolean);
  const hits = (su.found || []).filter((r) => su.picked.has(r.path) || words.every((w) => `${r.name} ${r.path} ${r.host || ''}`.toLowerCase().includes(w)));
  const path = typedPath();
  const known = path && hits.some((r) => r.path.toLowerCase() === path.toLowerCase().replace(/[\\/]+$/, ''));
  $('#su-paste').hidden = !path || known;
  $('#su-paste').textContent = `Add ${path}`;
  $('#su-repos').innerHTML =
    hits
      .map((r) => {
        const right = r.added ? '<span class="n">Already in Atlas</span>' : `<span class="n">${esc(r.host || 'No remote')}</span>`;
        return `<label class="choice lit${r.added ? ' off' : ''}"><input type="checkbox" value="${esc(r.path)}"${su.picked.has(r.path) || r.added ? ' checked' : ''}${r.added ? ' disabled' : ''}>
          <span class="grow"><b>${esc(r.name)}</b><code>${esc(r.path)}</code></span>${right}<span class="ago">${r.used ? ago(r.used) : ''}</span></label>`;
      })
      .join('') || (su.found && su.found.length && !path ? '<p class="hint">None of them match.</p>' : '');
  countPicked();
}
function countPicked() {
  const n = su.picked.size;
  say(n ? `${n} selected` : '');
}
$('#su-repos').addEventListener('change', (e) => {
  const r = su.found.find((x) => x.path === e.target.value);
  e.target.checked ? su.picked.set(r.path, r) : su.picked.delete(r.path);
  countPicked();
});
$('#su-filter').addEventListener('input', renderRepos);
$('#su-filter').addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && !$('#su-paste').hidden) addPath();
});
$('#su-paste').addEventListener('click', addPath);
async function addPath() {
  const path = typedPath();
  if (!path) return;
  $('#su-paste').disabled = true;
  try {
    const r = branchesOfRepo(await post('/api/setup/inspect', { path }));
    let item = (su.found || []).find((x) => x.path === r.path);
    if (!item) su.found = [(item = { name: r.name, path: r.path, host: r.host, used: 0 }), ...(su.found || [])];
    if (!item.added) {
      su.picked.set(item.path, item);
      su.info.set(item.path, r);
    }
    $('#su-filter').value = '';
    renderRepos();
    if (item.added) say(`${item.name} is already in Atlas`);
  } catch (e) {
    say(e.message, true);
  }
  $('#su-paste').disabled = false;
}
$('#su-next').addEventListener('click', () => {
  if (!su.picked.size) return say('Select at least one repository', true);
  for (const path of su.info.keys()) if (!su.picked.has(path)) su.info.delete(path);
  if (!su.picked.has(su.repo)) su.repo = [...su.picked.keys()][0];
  goTo(2);
  su.picked.forEach((r, path) => {
    if (!su.info.get(path)?.refs) readBranches(path);
  });
  renderBranches();
});
$('#su-cancel').addEventListener('click', () => showTab('settings'));

// --- 2: branches ---
// The server's suggestion, ready to be changed: what is ticked, and whether later releases are followed.
function branchesOfRepo(r) {
  return { ...r, on: new Set(r.chosen), follow: true };
}
async function readBranches(path) {
  su.info.set(path, { loading: true });
  const r = await post('/api/setup/inspect', { path }).then(branchesOfRepo, (e) => ({ error: e.message }));
  if (!su.picked.has(path)) return;
  su.info.set(path, r);
  if (su.step === 2) renderBranches();
}

const FEW = 8;
function renderBranches() {
  const several = su.picked.size > 1;
  $('#su-tabs').hidden = !several;
  $('#su-tabs').innerHTML = [...su.picked]
    .map(([path, r]) => {
      const i = su.info.get(path);
      const n = i.refs ? i.on.size : i.error ? "can't be read" : '';
      return `<button data-path="${esc(path)}" title="${esc(path)}" class="${path === su.repo ? 'on' : ''}${i.error ? ' bad' : ''}" aria-pressed="${path === su.repo}">${esc(r.name)} <span>${n}</span></button>`;
    })
    .join('');
  const r = su.info.get(su.repo);
  const list = $('#su-branches');
  $('#su-branch-row').hidden = !r.refs || r.refs.length <= FEW;
  $('#su-more').hidden = true;
  if (!r.refs) {
    list.innerHTML = r.loading ? '<p class="hint busy">Reading its branches…</p>' : `<p class="hint err">${esc(r.error)}. <button class="link" data-leave>Leave it out</button></p>`;
  } else {
    const words = $('#su-branch-filter').value.toLowerCase().split(/\s+/).filter(Boolean);
    const all = su.all || words.length;
    const hits = r.refs.filter((x, i) => (all ? words.every((w) => x.name.toLowerCase().includes(w)) : i < FEW || r.on.has(x.name)));
    const shown = hits.slice(0, 200);
    list.innerHTML =
      shown
        .map(
          (x) => `<label class="choice lit"><input type="checkbox" value="${esc(x.name)}"${r.on.has(x.name) ? ' checked' : ''}>
          <code class="grow">${esc(x.name)}</code><span class="ago">${x.time ? ago(x.time) : ''}</span></label>`,
        )
        .join('') || '<p class="hint">No branch matches.</p>';
    const more = (all ? hits.length : r.refs.length) - shown.length;
    $('#su-more').hidden = more <= 0;
    $('#su-more').disabled = !!all;
    $('#su-more').textContent = all ? `${more} more: filter to narrow` : `Show all ${r.refs.length} branches`;
  }
  renderChoice();
}
// What depends on the ticks: the count on the tab, whether there are releases to follow, and the preview.
function renderChoice() {
  const r = su.info.get(su.repo);
  const on = r.refs ? r.refs.filter((x) => r.on.has(x.name)) : [];
  const tab = document.querySelector('#su-tabs .on span');
  if (tab && r.refs) tab.textContent = on.length;
  const releases = on.some((x) => x.release);
  $('#su-follow').parentElement.hidden = !releases;
  $('#su-follow').checked = !!r.follow;
  const last = on.length - 1;
  const presence = on.map((x, i) => ({ branch: x.name, kind: 'branch', status: i && i === last ? 'missing' : i === 1 ? 'cp' : 'direct' }));
  $('#su-preview').hidden = !on.length;
  $('#su-preview-say').textContent = sayWhere(presence);
  $('#su-preview-names').innerHTML = nameLine(presence);
}
$('#su-tabs').addEventListener('click', (e) => {
  const b = e.target.closest('button');
  if (b) showRepo(b.dataset.path);
});
function showRepo(path) {
  su.repo = path;
  su.all = false;
  $('#su-branch-filter').value = '';
  renderBranches();
  document.querySelector('#su-tabs .on')?.focus();
}
$('#su-branches').addEventListener('click', (e) => {
  if (!e.target.closest('[data-leave]')) return;
  su.picked.delete(su.repo);
  su.info.delete(su.repo);
  if (su.picked.size) return showRepo([...su.picked.keys()][0]);
  goTo(1);
  renderRepos();
});
$('#su-branches').addEventListener('change', (e) => {
  const { on } = su.info.get(su.repo);
  e.target.checked ? on.add(e.target.value) : on.delete(e.target.value);
  say('');
  renderChoice();
});
$('#su-branch-filter').addEventListener('input', renderBranches);
$('#su-more').addEventListener('click', () => {
  su.all = true;
  renderBranches();
});
$('#su-follow').addEventListener('change', () => (su.info.get(su.repo).follow = $('#su-follow').checked));
$('#su-back').addEventListener('click', () => {
  goTo(1);
  renderRepos();
});

$('#su-start').addEventListener('click', async () => {
  const chosen = [...su.picked].map(([path, r]) => [path, r, su.info.get(path)]);
  if (chosen.some(([, , i]) => i.loading)) return say('Still reading branches. Try again in a moment.');
  for (const [path, r, i] of chosen) {
    const wrong = i.error ? `${r.name} can't be read. Leave it out to go on.` : i.on.size ? '' : `Select at least one branch of ${r.name}`;
    if (!wrong) continue;
    if (su.repo !== path) showRepo(path);
    return say(wrong, true);
  }
  const order = (i) => i.refs.map((x) => x.name).filter((n) => i.on.has(n));
  const repos = chosen.map(([, r, i]) => ({ name: r.name, path: i.path, branches: order(i), follow: i.follow }));
  const go = $('#su-start');
  go.disabled = true;
  try {
    await (su.adding ? addToSettings(repos) : save(repos));
  } catch (e) {
    say(e.message, true);
  }
  go.disabled = false;
});
async function addToSettings(repos) {
  const r = await post('/api/setup/draft', { text: ed.value, repos });
  ed.value = r.text;
  su.step = 0;
  showTab('settings');
  set.repo = r.check.repos.length - 1;
  setCheck(r.check);
  if (r.check.ok) message('ok', `Added ${repos.map((x) => x.name).join(', ')}. Save to put it in force.`);
}
async function save(repos) {
  // Set up in another tab or by hand meanwhile: then that is what counts.
  if ((await api('/api/status')).setup !== 'missing') return location.reload();
  const { text: base } = await api('/api/settings');
  const { text, check } = await post('/api/setup/draft', { text: base, repos, since: $('#su-since').value });
  if (!check.ok) throw new Error(check.error.message);
  await post('/api/settings', { text, base });
  goTo(3);
  $('#su-log').innerHTML = repos.map((r) => `<li class="wait">${esc(r.name)}: waiting</li>`).join('');
  renderExtras();
  watchIndex();
}

// --- 3: the first index ---
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
async function watchIndex() {
  while (su.step === 3 || su.queue.length) {
    try {
      const [s, all] = await Promise.all([api('/api/status'), api('/api/repos')]);
      su.status = s;
      su.repos = all;
      if (!s.job.running && su.queue.length) {
        const [, run] = su.queue.shift();
        await run();
        if (su.step !== 3) pollJob();
      }
      if (su.step === 3) renderIndex(s.job, all);
      await wait(s.job.running ? 700 : 1500);
    } catch {
      await wait(1500);
    }
  }
}
function renderIndex(job, all) {
  const ready = all.filter((r) => r.ready);
  // Repositories are read in order: the first unfinished one is the one being read.
  const at = job.running && job.kind === 'index' ? all.find((r) => !r.ready) : null;
  const failed = (r) => !r.ready && !job.running && (job.log || []).findLast((l) => l.level === 'error' && l.message.startsWith(`${r.name}: `));
  $('#su-log').innerHTML = all
    .map((r) => {
      if (r.ready) return `<li class="done">${esc(r.name)}: ${plural(r.branches.length, 'branch', 'branches')}, ${plural(r.changes, 'change', 'changes')}</li>`;
      if (r === at) return `<li class="busy">${esc(job.message.startsWith(r.name) ? job.message : `${r.name}: ${job.message}`)}</li>`;
      const bad = failed(r);
      return bad ? `<li class="err">${esc(bad.message)}</li>` : `<li class="wait">${esc(r.name)}: waiting</li>`;
    })
    .join('');
  const over = !job.running && !su.queue.length;
  const bad = all.length - ready.length;
  $('#su-3 h2').textContent = !over ? 'Atlas is reading your history' : bad ? `Atlas couldn't read ${bad === all.length ? 'your repositories' : 'all of your repositories'}` : 'Your history is ready to search';
  $('#su-3-lead').textContent = over
    ? bad
      ? 'Fix what it says below and try again, or change the repository in Settings.'
      : 'From now on, only new commits are read.'
    : 'You can search as soon as the first repository is done.';
  $('#su-3 h3').textContent = over ? 'Optional extras' : 'While you wait, all optional';
  $('#su-retry').hidden = !over || !bad;
  $('#su-open').disabled = !ready.length && !over;
  renderExtras();
}

// Optional extras. Only the parts that change are touched, so nothing loses focus while the index runs.
function renderExtras() {
  const s = su.status || {};
  const infos = [...su.info.values()].filter((i) => i.refs);
  const linked = infos.filter((i) => i.links);
  const hosts = [...new Set(linked.map((i) => i.host))].join(' and ');
  extra('links', linked.length ? `${hosts}, worked out from the git remote` : 'The git remotes are not on GitHub or Azure DevOps. You can add link addresses in Settings.', {
    done: linked.length === infos.length ? 'On' : linked.length ? `On for ${linked.length} of ${infos.length}` : '',
    off: !linked.length,
  });
  if (!su.claude) extra('claude', s.claude === false ? 'Claude Code was not found on this computer' : 'Agents check whether something exists before they build it', { button: s.claude !== false });
  const n = Math.min(200, s.enrich_pending || 0);
  const describing = s.job && s.job.running && s.job.kind === 'enrich';
  const failed = su.described && s.job && s.job.kind === 'enrich' && !s.job.running && !s.job.ok;
  if (s.claude === false) extra('describe', 'Needs Claude Code', {});
  else if (describing) extra('describe', s.job.message, { done: 'Running' });
  else if (su.queue.some(([k]) => k === 'describe')) extra('describe', 'Starts when the index is done', { done: 'Queued' });
  else if (failed) extra('describe', s.job.message.replace(/^enrich failed: /, ''), { button: true, bad: true });
  else if (su.described) extra('describe', 'Search finds these changes by meaning as well', { done: 'Done' });
  else {
    extra('describe', `Claude describes ${n === 200 ? 'the newest 200 changes' : n ? `your ${plural(n, 'change', 'changes')}` : 'every change'}, a sentence each. This uses your Claude plan.`, { button: true });
    $('#su-x-describe button').disabled = !n;
  }
  $('#su-env-list').innerHTML = su.envs.map((e) => `<li>${esc(e.name)} <span>→ ${esc(e.git_ref)}</span></li>`).join('');
}
function extra(id, text, { done = '', button = false, bad = false }) {
  const row = $(`#su-x-${id}`);
  const sub = row.querySelector('.sub');
  if (sub.textContent !== text) sub.textContent = text;
  sub.classList.toggle('err', bad);
  row.querySelector('.state').textContent = done;
  const b = row.querySelector('button');
  if (b) b.hidden = !button;
}

$('#su-x-claude button').addEventListener('click', async (e) => {
  const b = e.currentTarget;
  b.disabled = true;
  b.textContent = 'Connecting…';
  su.claude = true;
  try {
    const r = await post('/api/setup/claude');
    extra('claude', r.new ? 'New Claude Code sessions can ask Atlas' : 'Claude Code already had a server called atlas, which was left as it is', { done: 'Connected' });
  } catch (err) {
    extra('claude', err.message, { button: true, bad: true });
  }
  b.disabled = false;
  b.textContent = 'Connect';
});
$('#su-x-describe button').addEventListener('click', () => {
  su.queue.push(['describe', () => ((su.described = true), api('/api/enrich?limit=200', { method: 'POST' }))]);
  renderExtras();
});
$('#su-retry').addEventListener('click', async () => {
  $('#su-retry').hidden = true;
  await api('/api/index', { method: 'POST' });
});

// Environments: a name and what is deployed there. Saved at once, and in the index after another, short run.
$('#su-env-open').addEventListener('click', () => {
  const one = su.repos.length < 2;
  $('#su-env-open').hidden = true;
  $('#su-env').hidden = false;
  $('#su-env-repo').hidden = one;
  $('#su-env-repo').innerHTML = su.repos.map((r, i) => `<option value="${i}">${esc(r.name)}</option>`).join('');
  fillEnvRefs();
  (one ? $('#su-env-name') : $('#su-env-repo')).focus();
});
const fillEnvRefs = () => {
  // Written to the file in the order they were picked.
  const r = su.info.get([...su.picked.keys()][+$('#su-env-repo').value || 0]);
  $('#su-env-refs').innerHTML = (r.refs || []).slice(0, 300).map((x) => `<option value="${esc(x.name)}">`).join('');
};
$('#su-env-repo').addEventListener('change', fillEnvRefs);
$('#su-env').addEventListener('submit', async (e) => {
  e.preventDefault();
  const env = { op: 'add_environment', repo: +$('#su-env-repo').value || 0, name: $('#su-env-name').value.trim(), git_ref: $('#su-env-ref').value.trim() };
  const said = $('#su-x-env .sub');
  try {
    const { text: base } = await api('/api/settings');
    const { text, check } = await post('/api/settings/edit', { text: base, edit: env });
    if (!check.ok) throw new Error(check.error.message);
    if (!check.repos[env.repo].environments.some((x) => x.name === env.name && x.resolves)) throw new Error(`${env.git_ref} is not a branch, tag or commit in this repository`);
    const saved = await post('/api/settings', { text, base });
    if (!saved.indexing && !su.queue.some(([k]) => k === 'index')) su.queue.push(['index', () => api('/api/index', { method: 'POST' })]);
    su.envs.push(env);
    said.textContent = 'Every change shows whether it has reached it';
    said.classList.remove('err');
    $('#su-env-name').value = $('#su-env-ref').value = '';
    $('#su-env-name').focus();
    renderExtras();
  } catch (err) {
    said.textContent = err.message;
    said.classList.add('err');
  }
});

// Into Atlas: the search box with the latest changes under it, to have something to look at.
$('#su-open').addEventListener('click', async () => {
  su.step = 0;
  document.body.classList.remove('setup');
  showTab('search');
  $('#q').focus();
  await loadRepos();
  loadFacets();
  pollJob();
  // An open-ended date counts as a filter, and filters alone list the newest changes.
  const latest = await api('/api/search?q=&since=2000-01-01&sort=newest&limit=5');
  if ($('#q').value) return;
  $('#results').innerHTML = `<p class="hint lead">The latest changes. Search by what a change does, or by a work item, pull request or commit.</p>${latest.map(card).join('')}`;
});

$('#set-add').addEventListener('click', () => openSetup(true));
