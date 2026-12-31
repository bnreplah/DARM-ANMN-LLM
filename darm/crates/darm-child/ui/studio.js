'use strict';
{
  const $ = (id) => document.getElementById(id);
  // Everything shown comes in as text, never as markup.
  const el = (tag, props = {}, ...kids) => {
    const node = Object.assign(document.createElement(tag), props);
    node.append(...kids);
    return node;
  };

  // The key arrives after "#", which browsers do not send to servers.
  const fromLink = new URLSearchParams(location.hash.slice(1)).get('key');
  if (fromLink) {
    sessionStorage.setItem('key', fromLink);
    history.replaceState(null, '', location.pathname);
  }
  const key = sessionStorage.getItem('key') || '';

  const call = async (method, path, body) => {
    const reply = await fetch('/api' + path, {
      method,
      headers: { Authorization: 'Bearer ' + key, 'Content-Type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await reply.text();
    let data;
    try { data = JSON.parse(text); } catch { data = { error: text }; }
    if (!reply.ok) throw new Error(data.error || 'The studio refused that.');
    return data;
  };
  const notice = (text) => { $('notice').textContent = text; $('notice').hidden = !text; };
  const attempt = async (work) => {
    try { notice(''); await work(); } catch (error) { notice(error.message); }
    await refresh();
  };

  const TIERS = [
    ['consolidator', 'Upper council', 'the largest models; consulted when the tiers below disagree'],
    ['deliberative', 'Middle tier', 'mid-size models'],
    ['reflex', 'Base', 'tiny and 1-bit models; they answer and vote first'],
  ];
  const STARTUP = [
    ['chamber_size', 'Models per chamber', 3, 5, 3],
    ['max_members', 'Most models asked per question', 2, 15, 9],
    ['max_calls', 'Most model calls per question', 2, 48, 24],
    ['consensus_milli', 'Agreement needed (per thousand)', 501, 1000, 750],
    ['audit_milli', 'Decisions double-checked (per thousand)', 0, 1000, 100],
  ];

  let state = null;
  let draft = null; // { seats: [{model, rank, group}], council } while editing
  let shown = '';

  const saved = () => ({
    seats: [
      ...state.fabric.children.map((c) => ({ model: c.name, rank: c.rank, group: c.group })),
      ...state.fabric.placements.map((p) => ({ ...p })),
    ],
    council: { ...state.fabric.council },
  });
  const current = () => draft || saved();
  const change = (edit) => {
    draft = structuredClone(current());
    edit(draft);
    drawFabric();
  };
  const isChild = (model) => state.fabric.children.some((c) => c.name === model);
  const isOnline = (model) => (state.models || []).includes(model);

  const rankSelect = (value, onchange) => {
    const select = el('select', { onchange: () => onchange(select.value) });
    for (const [rank, title] of TIERS) select.append(el('option', { value: rank, textContent: title }));
    select.value = value;
    return select;
  };

  const modelCard = (seat) => {
    const edit = (change_) => change((d) => change_(d.seats.find((s) => s.model === seat.model)));
    const rank = rankSelect(seat.rank, (value) => edit((s) => { s.rank = value; }));
    rank.ariaLabel = 'Tier of ' + seat.model;
    const group = el('input', {
      value: seat.group.join('/'), placeholder: 'no group', ariaLabel: 'Group of ' + seat.model,
      onchange: () => edit((s) => { s.group = group.value.trim().split('/').filter(Boolean); }),
    });
    const child = isChild(seat.model);
    const remove = el('button', {
      type: 'button', textContent: 'Remove', ariaLabel: 'Remove ' + seat.model,
      onclick: () => {
        if (!child) {
          change((d) => { d.seats = d.seats.filter((s) => s.model !== seat.model); });
        } else if (confirm(`Delete ${seat.model} and its model file from this machine?`)) {
          attempt(() => call('DELETE', '/children/' + encodeURIComponent(seat.model)));
        }
      },
    });
    const about = (child ? 'child model' : 'mesh model') + (isOnline(seat.model) ? '' : ', not running');
    return el('div', { className: 'model' }, el('strong', {}, seat.model + ' ', el('small', {}, about)), rank, group, remove);
  };

  const drawLanes = () => {
    const { seats } = current();
    const lanes = TIERS.map(([rank, title, about]) => {
      const groups = new Map();
      for (const seat of seats.filter((s) => s.rank === rank)) {
        const path = seat.group.join('/');
        groups.set(path, [...(groups.get(path) || []), seat]);
      }
      const boxes = [...groups].sort(([a], [b]) => a.localeCompare(b)).map(([path, members]) =>
        el('div', { className: 'group' }, el('p', {}, path || 'No group'), ...members.map(modelCard)));
      if (!boxes.length) boxes.push(el('p', { className: 'hint' }, 'No model placed here.'));
      return el('div', { className: 'lane ' + rank }, el('h2', {}, title, el('span', {}, about)),
        el('div', { className: 'groups' }, ...boxes));
    });
    const loose = (state.models || []).filter((m) => !seats.some((s) => s.model === m));
    if (loose.length) {
      lanes.push(el('div', { className: 'lane' },
        el('h2', {}, 'On the mesh, not placed', el('span', {}, 'DARM picks a tier from their size')),
        el('div', { className: 'groups' }, ...loose.map((model) => el('button', {
          type: 'button', textContent: 'Place ' + model,
          onclick: () => change((d) => { d.seats.push({ model, rank: 'deliberative', group: [] }); }),
        })))));
    }
    $('lanes').replaceChildren(...lanes);
  };

  const drawStartup = () => {
    const { council } = current();
    const mode = el('select', { id: 'mode', onchange: () => change((d) => { d.council.mode = mode.value || null; }) });
    for (const [value, text] of [['', 'Off unless DARM_COUNCIL says otherwise'], ['off', 'Off'],
      ['opt-in', 'Only when a request asks for it'], ['always', 'For every question']]) {
      mode.append(el('option', { value, textContent: text }));
    }
    mode.value = council.mode || '';
    const numbers = STARTUP.map(([name, text, min, max, usual]) => number(name, text, min, max, usual, council));
    const only = el('input', {
      id: 'only', type: 'checkbox', checked: council.placed_only,
      onchange: () => change((d) => { d.council.placed_only = only.checked; }),
    });
    $('startup').replaceChildren(el('label', {}, 'Use the council', mode), ...numbers,
      el('label', { className: 'check' }, only, 'Only ask models placed above'));
  };

  const choice = (id, label, value, options, apply) => {
    const select = el('select', { id, onchange: () => change((d) => apply(d.council, select.value)) });
    for (const [option, text] of options) select.append(el('option', { value: option, textContent: text }));
    select.value = value;
    return el('label', {}, label, select);
  };
  const number = (name, text, min, max, usual, council) => {
    const input = el('input', {
      id: name, type: 'number', min, max, placeholder: String(usual), value: council[name] ?? '',
      onchange: () => {
        if (!input.reportValidity()) return;
        change((d) => { d.council[name] = input.value === '' ? null : Number(input.value); });
      },
    });
    return el('label', {}, text, input);
  };

  const drawRouter = () => {
    const { council, seats } = current();
    const on = council.router === true ? 'on' : council.router === false ? 'off' : '';
    $('router').replaceChildren(
      choice('router-on', 'Use the router', on,
        [['', 'Off unless DARM_ROUTER says otherwise'], ['on', 'On'], ['off', 'Off']],
        (c, v) => { c.router = v === '' ? null : v === 'on'; }),
      choice('router-verifier', 'Who may verify', council.router_verifier || '',
        [['', 'Middle and upper tiers'], ['upper', 'Upper council only']],
        (c, v) => { c.router_verifier = v || null; }),
      number('router_confidence', 'Evidence needed, as odds (4 means 4 to 1)', 2, 100, 4, council),
      number('router_min_verifiers', 'Different models that must approve', 1, 3, 1, council),
      number('router_ttl_hours', 'Hours an answer is remembered', 1, 720, 168, council));
    const tiers = council.router_verifier === 'upper' ? ['consolidator'] : ['consolidator', 'deliberative'];
    const placed = seats.filter((s) => tiers.includes(s.rank)).length;
    const need = council.router_min_verifiers || 1;
    $('router-need').textContent = placed > need ? `${placed} placed models may verify.`
      : placed === need ? `${placed} placed model(s) may verify, just enough: answers they write themselves cannot be reused.`
        : `${placed} of the ${need} verifier(s) needed are placed. Unless larger unplaced models join them, every question goes to the council.`;
  };

  const drawFabric = () => {
    // Rebuilding a control someone is typing in would lose their text.
    const focus = document.activeElement?.id;
    drawLanes();
    drawStartup();
    drawRouter();
    if (focus) $(focus)?.focus();
    $('savebar').hidden = !draft;
  };

  const drawRun = () => {
    const chosen = $('add-import').value;
    const options = state.imports.map((i) => el('option', { value: i.name, textContent: `${i.name} (${i.kind})` }));
    $('add-import').replaceChildren(...options);
    if (state.imports.some((i) => i.name === chosen)) $('add-import').value = chosen;
    $('add-hint').textContent = `Put GGUF files or safetensors model folders in ${state.imports_dir}.`
      + (state.can_convert ? '' : ' Converting safetensors needs the studio started with --converter.');
    const { job } = state;
    $('job').textContent = job.running ? `Adding ${job.name}. Large models take a few minutes.`
      : job.error ? `${job.name} was not added: ${job.error}` : job.name ? `${job.name} is in the fabric.` : '';
    $('job').classList.toggle('bad', !!job.error);
    $('add').querySelector('button').disabled = job.running || !state.imports.length;
    $('serving').textContent = state.serving ? 'This studio is serving the child models on 127.0.0.1:8791.'
      : state.can_serve ? 'This studio is not serving the child models.'
        : 'Run "darm-child serve", or start the studio with --llama-server to do it from here.';
    $('serve').hidden = !state.can_serve;
    $('serve').textContent = state.serving ? 'Stop child models' : 'Start child models';
    const quoted = "'" + state.manifest_path.replaceAll("'", "'\\''") + "'";
    $('command').textContent = `DARM_COUNCIL_CHILDREN=${quoted} mesh-llm client`;
  };

  const drawRouterState = () => {
    const r = state.council?.router;
    $('router-state').textContent = !r ? 'The running node is not reachable.'
      : `Running node: router ${r.enabled ? 'on' : 'off'}, ${r.remembered} answers stored. Since it started: `
        + `${r.counters.exact} computed exactly, ${r.counters.recalled} reused, ${r.counters.solo} answered alone, ${r.counters.direct} answered by the upper tier, ${r.counters.council} sent to the council, ${r.counters.refused} refused by verifiers.`;
    $('forget').disabled = !r?.remembered;
  };

  const drawStatus = () => {
    const items = [];
    const add = (text, bad) => items.push(el('li', { className: bad ? 'bad' : '' }, text));
    add(state.models ? `Node: ${state.models.length} models` : 'Node: not reachable', !state.models);
    if (state.council) add('Council: ' + { off: 'off', opt_in: 'on request', always: 'every question' }[state.council.mode]);
    if (state.restart_needed) add('Restart the node to use the saved fabric', true);
    $('status').replaceChildren(...items);
  };

  const scoreRow = (label, right, asked) => el('div', { className: 'score' }, el('span', {}, label),
    el('progress', { max: Math.max(asked, 1), value: right, ariaLabel: label }), el('span', {}, `${right} of ${asked}`));

  const drawTraining = () => {
    const t = state.training;
    const running = t.state === 'running';
    $('start').disabled = running;
    $('stop').disabled = !running;
    $('train-title').textContent = { idle: 'Results', running: `Round ${t.rounds.length} of ${t.planned_rounds}`,
      finished: 'Training finished', stopped: 'Training stopped', failed: 'Training failed' }[t.state];
    const rows = t.rounds.flatMap((r, i) => [
      scoreRow(`Round ${i + 1}, practice`, r.practice.right, r.practice.asked),
      ...(r.held_out.asked ? [scoreRow(`Round ${i + 1}, held out`, r.held_out.right, r.held_out.asked)] : []),
    ]);
    if (!rows.length) rows.push(el('p', { className: 'hint' }, 'Nothing yet. Start training to see the share of right answers per round.'));
    else rows.push(el('p', { className: 'hint' }, `${t.taught} results taught, ${t.unanswered} questions without a council answer.`));
    if (t.message) rows.push(el('p', { className: 'bad' }, t.message));
    $('rounds-out').replaceChildren(...rows);

    const members = state.council?.members || [];
    $('trust').replaceChildren(...(members.length ? members.map((m) => {
      const label = m.member.replace(/@$/, '');
      const weight = (m.weight_milli / 1000).toFixed(2);
      return el('div', { className: 'score' }, el('span', {}, label),
        el('progress', { max: 1000, value: m.weight_milli - 500, ariaLabel: 'Trust in ' + label }), el('span', {}, `${weight}×`));
    }) : [el('p', { className: 'hint' }, 'No history yet. Every model starts at 1.00×; votes range from 0.50× to 1.50×.')]));
    $('recent').replaceChildren(...t.recent.map((s) => el('li', {},
      el('p', {}, el('strong', {}, s.prompt)),
      el('p', {}, s.answer || '(no answer)'),
      el('p', { className: s.right ? 'hint' : 'hint bad' }, (s.right ? 'Right' : 'Wrong') + (s.held_out ? ', held out' : '')))));
  };

  const table = (heads, rows) => el('table', {},
    el('thead', {}, el('tr', {}, ...heads.map((h) => el('th', { scope: 'col' }, h)))),
    el('tbody', {}, ...rows.map((cells) => el('tr', {}, ...cells.map((c) => el('td', {}, c))))));
  const share = (t) => (t.of ? `${t.right} of ${t.of}` : 'none seen');

  const drawCalibration = () => {
    const c = state.calibration;
    const running = c.state === 'running';
    $('calibrate').disabled = running || state.training.state === 'running';
    $('calibrate-stop').disabled = !running;
    $('calibration').hidden = c.state === 'idle';
    $('calibration-title').textContent = { idle: '', running: `Calibrating: question ${c.done + 1} of ${c.total}`,
      finished: 'Calibration finished', stopped: 'Calibration stopped', failed: 'Calibration failed' }[c.state];
    const out = [];
    if (c.message) out.push(el('p', { className: 'bad' }, c.message));
    if (c.models.length) {
      out.push(table(['Model', 'Own answers right', 'Cut off, not scored', 'Right answers approved', 'Wrong answers approved'],
        c.models.map((m) => [m.model, share(m.solved), String(m.cut_off), share(m.approved_right), share(m.approved_wrong)])));
    }
    if (c.held_out.length) {
      out.push(el('h3', {}, 'On questions held back from calibration'),
        table(['Judge', 'Right answers approved', 'Wrong answers approved'],
          c.held_out.map((h) => [h.judge, share(h.approved_right), share(h.approved_wrong)])));
    } else if (c.state === 'finished') {
      out.push(el('p', { className: 'hint' }, 'Give 8 or more questions to measure the combined panel on ones held back.'));
    }
    $('calibration-out').replaceChildren(...out);
  };

  const parseExamples = () => $('examples').value.split('\n').map((l) => l.trim()).filter(Boolean).map((line, i) => {
    const at = line.includes('\t') ? line.lastIndexOf('\t') : line.lastIndexOf('=>');
    if (at < 1) throw new Error(`Line ${i + 1} has no answer. Write: question => answer`);
    const accept = line.slice(at).replace(/^(\t|=>)/, '').split('|').map((a) => a.trim()).filter(Boolean);
    return { prompt: line.slice(0, at).trim(), accept };
  });
  const countExamples = () => {
    try { $('count').textContent = `${parseExamples().length} questions`; } catch (e) { $('count').textContent = e.message; }
  };

  const refresh = async () => {
    let next;
    try { next = await call('GET', '/state'); } catch (error) { notice(error.message); return; }
    state = next;
    // Do not redraw the board under the pointer unless something changed.
    const board = JSON.stringify([state.fabric, state.models]);
    if (board !== shown && !(draft && shown)) { shown = board; drawFabric(); }
    drawRun();
    drawStatus();
    drawRouterState();
    drawTraining();
    drawCalibration();
  };

  const show = (name) => {
    for (const tab of ['fabric', 'train']) {
      $(tab).hidden = tab !== name;
      $('tab-' + tab).ariaPressed = String(tab === name);
    }
  };
  $('tab-fabric').onclick = () => show('fabric');
  $('tab-train').onclick = () => show('train');
  $('discard').onclick = () => { draft = null; drawFabric(); };
  $('save').onclick = () => attempt(async () => { await call('PUT', '/fabric', draft); draft = null; shown = ''; });
  $('serve').onclick = () => attempt(() => call('POST', '/serving', { run: !state.serving }));
  $('add').onsubmit = (event) => {
    event.preventDefault();
    const penalty = $('add-penalty').value;
    attempt(() => call('POST', '/children', {
      name: $('add-name').value, import: $('add-import').value, rank: $('add-rank').value,
      group: $('add-group').value.trim().split('/').filter(Boolean),
      sha256: $('add-sha').value.toLowerCase(), chat_template: $('add-template').value || null,
      repeat_penalty_milli: penalty ? Math.round(Number(penalty) * 1000) : null,
    }));
  };
  $('examples').oninput = countExamples;
  $('start').onclick = () => attempt(() => call('POST', '/training', { examples: parseExamples(), rounds: Number($('rounds').value) }));
  $('forget').onclick = () => {
    if (confirm('Forget every stored answer on this node?')) attempt(() => call('DELETE', '/router'));
  };
  $('calibrate').onclick = () => attempt(() => call('POST', '/calibration', { examples: parseExamples() }));
  $('calibrate-stop').onclick = () => attempt(() => call('DELETE', '/calibration'));
  $('stop').onclick = () => attempt(() => call('DELETE', '/training'));

  for (const [rank, title] of [...TIERS].reverse()) $('add-rank').append(el('option', { value: rank, textContent: title }));
  const start = async () => {
    await refresh();
    if (!state) return;
    const examples = await call('GET', '/examples');
    $('examples').value = examples.map((e) => `${e.prompt} => ${e.accept.join(' | ')}`).join('\n');
    countExamples();
    setInterval(refresh, 3000);
  };
  start();
}
