'use strict';
// Nothing of a drive is written down in the browser: no cookies, no storage. Names and texts only ever go into the
// page as text. The keys are in the worker.
(() => {
const PIECE = 1024 * 1024, AT_ONCE = 4, IDLE = 30 * 60e3;
const SHOWN_AT_ONCE = 300, LARGEST_SHOWN = 200 * PIECE, LARGEST_TEXT = 2 * PIECE;
const phone = /Android|iPhone|iPad|Mobile/.test(navigator.userAgent) || (navigator.maxTouchPoints > 2 && /Mac/.test(navigator.platform));
const NOBODY = '00000000-0000-0000-0000-000000000000';
const LARGEST_SAVED = (phone ? 500 : 2000) * PIECE;
const app = document.getElementById('app'), sayBox = document.getElementById('say');

// --- Building the page

const SVG = 'http://www.w3.org/2000/svg';
const PATHS = {
  folder: 'M3 6.5A2.5 2.5 0 0 1 5.5 4h4l2.2 2.5h6.8A2.5 2.5 0 0 1 21 9v8.5a2.5 2.5 0 0 1-2.5 2.5h-13A2.5 2.5 0 0 1 3 17.500Z',
  file: 'M6 2.500h8l5 5V20a1.500 1.500 0 0 1-1.500 1.500h-11.500A1.500 1.500 0 0 1 4.500 20V4A1.500 1.500 0 0 1 6 2.500Z',
};
const LINES = {
  drive: 'M3.500 7A2.500 2.500 0 0 1 6 4.500h3.500l2.200 2.500H18A2.500 2.500 0 0 1 20.500 9.500V17a2.500 2.500 0 0 1-2.500 2.500H6A2.500 2.500 0 0 1 3.500 17Z',
  photos: 'M4 6.500A2.500 2.500 0 0 1 6.500 4h11A2.500 2.500 0 0 1 20 6.500v11a2.500 2.500 0 0 1-2.500 2.500h-11A2.500 2.500 0 0 1 4 17.500ZM4.500 17l4.700-5 3.600 3.800 2.600-2.600 4.100 4M15.500 8.500h.01',
  trash: 'M4.500 6.500h15M9.500 6V4.500h5V6M6.500 6.500l.8 12.200a1.500 1.500 0 0 0 1.500 1.300h6.400a1.500 1.500 0 0 0 1.500-1.300l.8-12.200M10 10.500v5.500M14 10.500v5.500',
  search: 'M10.500 17.500a7 7 0 1 0 0-14 7 7 0 0 0 0 14ZM20.500 20.500l-5-5',
  plus: 'M12 5v14M5 12h14', more: 'M12 5.500h.01M12 12h.01M12 18.500h.01', close: 'M6 6l12 12M18 6L6 18',
  out: 'M14 4.500h3.500A2 2 0 0 1 19.500 6.500v11a2 2 0 0 1-2 2H14M10 8l-4 4 4 4M6.500 12H15',
  save: 'M12 4v11M7.500 10.500L12 15l4.500-4.500M5 19.500h14', upload: 'M12 15.500v-11M7.500 9L12 4.500 16.500 9M5 19.500h14',
  rename: 'M4.500 19.500l.8-3.800L16 5l3 3L8.300 18.700ZM14 7l3 3', back: 'M14.500 5.500L8 12l6.500 6.500', forward: 'M9.500 5.500L16 12l-6.500 6.500',
  grid: 'M4.500 4.500h6v6h-6ZM13.500 4.500h6v6h-6ZM4.500 13.500h6v6h-6ZM13.500 13.500h6v6h-6Z', list: 'M8.500 6.500h11M8.500 12h11M8.500 17.500h11M4.500 6.500h.01M4.500 12h.01M4.500 17.500h.01',
  move: 'M3.500 7A2.500 2.500 0 0 1 6 4.500h3.500l2.200 2.500H18A2.500 2.500 0 0 1 20.500 9.500V17a2.500 2.500 0 0 1-2.500 2.500H6A2.500 2.500 0 0 1 3.500 17ZM8.500 13.200h6.500M12.500 10.500l2.700 2.700-2.700 2.700',
  play: 'M8 5.500l10.500 6.500L8 18.500Z', restore: 'M5 12a7 7 0 1 0 2.200-5.100L4.500 9.500M4.500 5v4.500H9', again: 'M19 12a7 7 0 1 1-2.200-5.100L19.500 9.500M19.500 5v4.500H15',
};
function icon(name, size = 22) {
  const svg = document.createElementNS(SVG, 'svg'), path = document.createElementNS(SVG, 'path');
  const set = (on, all) => Object.entries(all).forEach(([key, value]) => on.setAttribute(key, value));
  set(svg, { viewBox: '0 0 24 24', width: size, height: size, 'aria-hidden': 'true' });
  const strong = name === 'more' || name === 'play';
  set(path, { d: LINES[name], fill: name === 'play' ? 'currentColor' : 'none', stroke: 'currentColor', 'stroke-width': strong ? 3 : 1.700, 'stroke-linecap': 'round', 'stroke-linejoin': 'round' });
  svg.append(path);
  return svg;
}
const ENDINGS = { zip: 'other' };
function family(item) {
  if (item.dir) return 'folder';
  const kind = item.kind;
  if (kind.startsWith('image/')) return 'picture';
  if (kind.startsWith('video/')) return 'film';
  if (kind.startsWith('audio/')) return 'sound';
  if (kind === 'application/pdf') return 'page';
  if (/sheet|excel|csv/.test(kind)) return 'sheet';
  if (/^text\/|word|document/.test(kind)) return 'text-file';
  return ENDINGS[item.name.split('.').pop()] ?? 'other';
}
/** A folder, or a sheet of paper in the colour of its kind with its ending on it. */
function kindIcon(item, size = 28) {
  const svg = document.createElementNS(SVG, 'svg'), path = document.createElementNS(SVG, 'path');
  svg.setAttribute('viewBox', '0 0 24 24'); svg.setAttribute('width', size); svg.setAttribute('height', size);
  svg.setAttribute('class', 'kind'); svg.setAttribute('aria-hidden', 'true');
  path.setAttribute('d', item.dir ? PATHS.folder : PATHS.file);
  path.style.fill = `var(--${family(item)})`;
  svg.append(path);
  if (!item.dir) {
    const text = document.createElementNS(SVG, 'text');
    const ending = item.name.includes('.') ? item.name.split('.').pop() : '';
    for (const [key, value] of Object.entries({ x: 11.800, y: 17, 'text-anchor': 'middle', 'font-size': 5.200, 'font-weight': 700, 'font-family': 'system-ui', fill: '#fff' })) text.setAttribute(key, value);
    text.textContent = /^[a-z0-9]{1,4}$/i.test(ending) ? ending.toUpperCase() : '';
    svg.append(text);
  }
  return svg;
}
function logo(width) {
  const svg = document.createElementNS(SVG, 'svg');
  svg.setAttribute('viewBox', '0 0 100 70'); svg.setAttribute('width', width); svg.setAttribute('height', width * .7); svg.setAttribute('aria-hidden', 'true');
  const make = (tag, all, ...inside) => {
    const made = document.createElementNS(SVG, tag);
    Object.entries(all).forEach(([key, value]) => made.setAttribute(key, value));
    made.append(...inside);
    return made;
  };
  svg.append(
    make('defs', {}, make('linearGradient', { id: 'sky', x1: .3, y1: 0, x2: .7, y2: 1 }, make('stop', { 'stop-color': '#38bdf8' }), make('stop', { offset: 1, 'stop-color': '#4338ca' }))),
    make('path', { fill: 'url(#sky)', d: 'M23 70A21 21 0 0 1 21 28 29 29 0 0 1 76 23 23.5 23.5 0 0 1 76 70Z' }),
    make('path', { fill: '#fff', d: 'M46 27a7 7 0 0 1 3.5 13L52 55H40l2.5-15A7 7 0 0 1 46 27Z' }));
  return svg;
}
/** Makes an element. What is not an element goes in as text. */
function el(tag, set = {}, ...inside) {
  const made = document.createElement(tag);
  for (const [key, value] of Object.entries(set)) {
    if (value === undefined || value === false || value === null) continue;
    if (key.startsWith('on')) made.addEventListener(key.slice(2), value);
    else if (key === 'class') made.className = value;
    else if (key in made && typeof value !== 'string') made[key] = value;
    else made.setAttribute(key, value === true ? '' : value);
  }
  made.append(...inside.flat().filter(one => one !== undefined && one !== null && one !== false));
  return made;
}
const button = (label, run, { look = '', picture, ...more } = {}) =>
  el('button', { type: 'button', class: `button ${look}`, onclick: run, ...more }, picture && icon(picture, 20), el('span', {}, label));
const round = (label, picture, run, more = {}) =>
  el('button', { type: 'button', class: 'round', title: label, 'aria-label': label, onclick: run, ...more }, icon(picture));

/** What comes from the encryption or the server may begin with a small letter. */
const sentence = text => text.charAt(0).toUpperCase() + text.slice(1);
let sayTimer;
function say(text, action, run) {
  clearTimeout(sayTimer);
  sayBox.replaceChildren(el('span', {}, sentence(text)), ...(action ? [el('button', { type: 'button', onclick: () => { sayBox.replaceChildren(); run(); } }, action)] : []));
  sayTimer = setTimeout(() => sayBox.replaceChildren(), action ? 9000 : 5000);
}

/** Asks in the middle of the page. Gives what was typed, `true`, or `null` if it was left. */
function ask({ title, text, yes, look = 'main', value, label }) {
  return new Promise(done => {
    const input = value === undefined ? null : el('input', { type: 'text', 'aria-label': label ?? title, maxlength: '250', autocomplete: 'off', spellcheck: 'false' });
    if (input) input.value = value;
    let answer = null;
    const box = el('dialog', { onclose: () => { box.remove(); done(answer); }, 'aria-label': title },
      el('form', { class: 'ask', onsubmit: event => {
        event.preventDefault();
        const typed = input?.value.trim();
        if (input && !typed) return;
        answer = input ? typed : true;
        box.close();
      } }, el('h2', {}, title), text && el('p', {}, text), input,
      el('div', { class: 'buttons' }, button('Cancel', () => box.close()), el('button', { class: `button ${look}` }, yes))));
    document.body.append(box);
    box.showModal();
    if (input) {
      input.focus();
      const dot = value.lastIndexOf('.');
      input.setSelectionRange(0, dot > 0 ? dot : value.length);
    }
  });
}

const day = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium' }), hour = new Intl.DateTimeFormat(undefined, { timeStyle: 'short' });
function when(seconds) {
  const date = new Date(seconds * 1000);
  if (!seconds || Number.isNaN(date.getTime())) return '';
  return date.toDateString() === new Date().toDateString() ? hour.format(date) : day.format(date);
}
function bytes(count) {
  if (count === 1) return '1 byte';
  const units = ['bytes', 'KB', 'MB', 'GB', 'TB'];
  let at = 0;
  while (count >= 1000 && at < 4) { count /= 1024; at++; }
  return `${at && count < 10 ? count.toFixed(1) : Math.round(count)} ${units[at]}`;
}
const things = (count, one = 'item', many = one + 's') => `${count.toLocaleString()} ${count === 1 ? one : many}`;

// --- The worker

const trusted = globalThis.trustedTypes?.createPolicy('drive', { createScriptURL: url => url }) ?? { createScriptURL: url => url };
let worker, asked = new Map(), number = 0;
function work(what, ...given) {
  return new Promise((done, failed) => {
    asked.set(++number, [done, failed]);
    const move = given.filter(one => one instanceof ArrayBuffer);
    worker.postMessage([number, what, ...given], move);
  });
}
async function startWorker() {
  const from = URL.createObjectURL(new Blob([document.getElementById('worker').textContent], { type: 'text/javascript' }));
  worker = new Worker(trusted.createScriptURL(from));
  URL.revokeObjectURL(from);
  worker.onmessage = ({ data: [which, good, answer] }) => {
    const waiting = asked.get(which);
    asked.delete(which);
    waiting?.[good ? 0 : 1](good ? answer : new Error(answer));
    if (!good && answer === 'older-copy' && token) olderCopy();
  };
  const broken = new Promise((_, failed) => { worker.onerror = () => failed(new Error('This browser cannot open your drive. Update it, or use the app.')); });
  const text = atob(document.getElementById('wasm').textContent.trim());
  const code = new Uint8Array(text.length);
  for (let at = 0; at < text.length; at++) code[at] = text.charCodeAt(at);
  await Promise.race([work('start', code.buffer), broken]);
}

// --- The server

class Refused extends Error {
  constructor(status, message) { super(message); this.status = status; }
}
let token = null;
const sleep = ms => new Promise(done => setTimeout(done, ms));
/** `how` is json, bytes or nothing. What can be asked for twice without harm is, if the connection breaks. */
async function api(method, path, { body, how, signal, tries = method === 'POST' ? 1 : 4, extra = {} } = {}) {
  // Belongs to whoever is signed in now, and ends with them.
  const mine = token;
  if (mine && stop) signal ??= stop.signal;
  for (let attempt = 1; ; attempt++) {
    signal?.throwIfAborted();
    let answer;
    try {
      const plain = body instanceof ArrayBuffer;
      answer = await fetch(`/api/v1/${path}`, {
        method, signal, credentials: 'omit', redirect: 'error', cache: 'no-store', referrerPolicy: 'no-referrer',
        headers: { ...(mine && { authorization: `Bearer ${mine}` }), ...(body !== undefined && { 'content-type': plain ? 'application/octet-stream' : 'application/json' }), ...extra },
        body: body === undefined || plain || typeof body === 'string' ? body : JSON.stringify(body),
      });
    } catch (error) {
      if (signal?.aborted) throw error;
      if (attempt >= tries) throw new Refused(0, 'The server cannot be reached. Check your connection.');
      await sleep(700 * 2 ** attempt);
      continue;
    }
    if (answer.ok) {
      try {
        return how === 'json' ? await answer.json() : how === 'bytes' ? await answer.arrayBuffer() : how === 'text' ? await answer.text() : undefined;
      } catch (error) {
        if (signal?.aborted || attempt >= tries) throw error;
        continue;
      }
    }
    if ((answer.status === 429 || answer.status >= 500) && attempt < tries) {
      const wait = Math.min(Number(answer.headers.get('retry-after')) || 2 ** attempt, 30);
      await sleep(wait * 1000);
      continue;
    }
    let message = '';
    try { message = String((await answer.json()).error ?? ''); } catch { /* not ours */ }
    if (answer.status === 401 && mine && mine === token) {
      leave('You were signed out. Sign in again.');
      throw new Refused(401, 'signed out');
    }
    throw new Refused(answer.status, (message || `The server answered with ${answer.status}.`).slice(0, 300));
  }
}

// --- Signing in and out

const BROWSER = { 'x-opsdesk-older-keys': '1', 'x-opsdesk-browser': '1' };
let doorTimer;
const [, invitation, suggested] = /^#join=([A-Z2-9]{4}(?:-[A-Z2-9]{4}){3})(?:&name=([a-z0-9._-]{1,40}))?$/.exec(location.hash) ?? [];
let typedName = suggested ?? '';
function warning() {
  return el('div', { class: 'trust', role: 'note' },
    el('p', {}, `Whoever controls ${location.hostname} could change this page and then read all your files and shared folders. So sign in here only if you trust them. The apps do not have this weakness.`),
    el('p', {}, 'Not your computer? A program on it can read what you type. Your phone is safer.'));
}
const field = (label, set) => {
  const input = el('input', { required: true, ...set });
  return [el('label', { class: 'field' }, label, input), input];
};
function door(...inside) {
  clearTimeout(doorTimer);
  app.replaceChildren(el('main', { class: 'door' }, ...inside));
  app.querySelector('input:not([value])')?.focus();
}
/** A form that shows what went wrong, and that it is busy. */
function form(run, yes, ...inside) {
  const problem = el('p', { class: 'problem', role: 'alert', hidden: true });
  const send = el('button', { class: 'button main' }, yes);
  const made = el('form', { onsubmit: async event => {
    event.preventDefault();
    problem.hidden = true;
    send.disabled = true;
    send.replaceChildren(el('i', { class: 'turn', 'aria-hidden': 'true' }), 'One moment…');
    try {
      await run();
    } catch (error) {
      problem.textContent = sentence(error.message);
      problem.hidden = false;
    } finally {
      send.disabled = false;
      send.replaceChildren(yes);
    }
  } }, ...inside.slice(0, -1), problem, send, inside.at(-1));
  return made;
}
const wrongPassword = error => { throw error.status === 401 ? new Error('The username or the password is not right.') : error; };

function showSignIn(message) {
  const [nameField, name] = field('Username or email', { name: 'username', autocomplete: 'username', autocapitalize: 'none', spellcheck: 'false' });
  const [wordField, word] = field('Password', { type: 'password', name: 'password', autocomplete: 'current-password' });
  name.value = typedName;
  door(form(async () => {
    typedName = name.value.trim().toLowerCase();
    const account = await work('account', typedName);
    const { salt_b64: salt } = await api('POST', 'auth/challenge', { body: { account_id: account }, how: 'json', extra: BROWSER });
    const proof = await work('password', typedName, word.value, salt);
    const answer = await api('POST', 'auth/login', { body: { account_id: account, auth_key_b64: proof }, how: 'json', extra: BROWSER }).catch(wrongPassword);
    word.value = '';
    if (answer.session_token) await enter(answer);
    else if (answer.challenge_token) showCode(answer.challenge_token);
    else throw new Error('The server gave an answer that makes no sense.');
  }, 'Sign in', logo(64), el('h1', {}, 'Open your drive'), el('p', { class: 'where' }, location.host),
  message && el('p', { role: 'alert' }, message), nameField, wordField, warning(),
  el('p', { class: 'small' }, 'Everything is opened and encrypted in this browser. You sign in again after you close or reload this page.')));
}

function showCode(challenge) {
  const back = () => { work('forgetPassword').catch(() => {}); showSignIn(); };
  const [codeField, code] = field('Code from your authenticator app, or a backup code', { name: 'code', autocomplete: 'one-time-code', autocapitalize: 'none', spellcheck: 'false' });
  door(form(async () => {
    const answer = await api('POST', 'auth/two-step/verify', { body: { challenge_token: challenge, code: code.value.trim() }, how: 'json', extra: BROWSER })
      .catch(error => { throw error.status === 401 ? new Error('That code is not right, or it took too long.') : error; });
    await enter(answer);
  }, 'Continue', logo(64), el('h1', {}, 'Enter your code'), codeField, button('Back', back)));
  // The keys from the password wait in the worker meanwhile, but not for somebody who has gone away.
  doorTimer = setTimeout(back, 10 * 60e3);
}

function showJoin(code) {
  const [nameField, name] = field('Choose a username', { name: 'username', autocomplete: 'username', autocapitalize: 'none', spellcheck: 'false', minlength: '3' });
  const [wordField, word] = field('Choose a password', { type: 'password', name: 'new-password', autocomplete: 'new-password', minlength: '12' });
  name.value = typedName;
  const [againField, again] = field('The same password again', { type: 'password', name: 'again', autocomplete: 'new-password' });
  door(form(async () => {
    typedName = name.value.trim().toLowerCase();
    if (typedName.length < 3 || /\s/.test(typedName)) throw new Error('The username needs at least 3 letters, and no spaces.');
    if (word.value.length < 12) throw new Error('The password needs at least 12 characters. Four random words are good.');
    if (word.value !== again.value) throw new Error('The two passwords are not the same.');
    const { body, key } = await work('newAccount', typedName, word.value, code);
    const answer = await api('POST', 'auth/register', { body, how: 'json', extra: BROWSER })
      .catch(error => { throw error.status === 401 ? new Error('This invitation does not work any more. Ask for a new one.') : error; });
    word.value = again.value = '';
    await begun(answer, 'openNew');
    showRecoveryKey(key);
  }, 'Join', logo(64), el('h1', {}, 'You are invited'), el('p', { class: 'where' }, location.host), nameField, wordField, againField, warning(),
  el('p', { class: 'small' }, 'Nobody can reset this password for you, not even whoever runs the server.')));
}
function showRecoveryKey(key) {
  door(el('div', { class: 'card' }, logo(64), el('h1', {}, 'Write down your recovery key'),
    el('p', {}, 'If you forget your password, this is the only way back to your files. Put it on paper or into a password manager. It is shown only now.'),
    el('div', { class: 'key' }, key),
    button('Copy it', () => navigator.clipboard.writeText(key).then(() => say('Copied'), () => say('Select it and copy it by hand'))),
    button('I wrote it down', drive, { look: 'main' })));
}

/** Takes the session, and opens the keys with what the worker has. */
async function begun(answer, how) {
  token = answer.session_token;
  try {
    // A server from before would give a session that may do everything, and lasts for months.
    if (!String(token).startsWith('opsb_')) throw new Error('This server is being updated. Try again in some minutes.');
    await work(how, JSON.stringify(answer.keystore));
  } catch (error) {
    signOutOnServer();
    throw error;
  }
  work('forgetPassword').catch(() => {});
  touched();
}
async function enter(answer) {
  await begun(answer, 'unlock');
  drive();
}
async function nameDevice() {
  const me = (await api('GET', 'devices', { how: 'json' })).find(device => device.current);
  if (!me) return;
  const agent = navigator.userAgent, is = (...pairs) => pairs.find(([sign]) => agent.includes(sign))?.[1];
  const browser = is(['Edg/', 'Edge'], ['Firefox/', 'Firefox'], ['OPR/', 'Opera'], ['Chrome/', 'Chrome'], ['Safari/', 'Safari']) ?? 'Browser';
  const system = is(['iPhone', 'iPhone'], ['iPad', 'iPad'], ['Android', 'Android'], ['Windows', 'Windows'], ['Mac OS', 'Mac'], ['Linux', 'Linux']);
  await api('PUT', `devices/${me.id}`, { body: { encrypted_info_b64: await work('deviceName', me.id, system ? `${browser} on ${system}` : browser) } });
}
function signOutOnServer() {
  if (!token) return;
  fetch('/api/v1/auth/logout', { method: 'POST', keepalive: true, credentials: 'omit', headers: { authorization: `Bearer ${token}` } }).catch(() => {});
  token = null;
}
const closers = new Set(), savedUrls = new Set();
/** Nothing of the drive stays in the memory of this page, nor what was shown of it. */
function wipe() {
  signOutOnServer();
  worker?.terminate();
  [...closers].forEach(close => close());
  savedUrls.forEach(url => URL.revokeObjectURL(url));
  savedUrls.clear();
  typedName = '';
  for (const [, failed] of asked.values()) failed(new Error('signed out'));
  asked = new Map();
  forgetDrive();
  document.querySelectorAll('dialog, .transfers, .drop').forEach(one => one.remove());
  clearTimeout(sayTimer);
  sayBox.replaceChildren();
  app.replaceChildren();
}
/** Starts from the beginning. */
function leave(message) {
  wipe();
  history.replaceState(null, '', location.pathname);
  startWorker().then(() => showSignIn(message), error => door(el('div', { class: 'card' }, el('p', { class: 'problem' }, error.message))));
}
async function signOut() {
  if (uploads.some(one => one.state === 'going' || one.state === 'waiting') &&
      !await ask({ title: 'Stop the uploads?', text: 'Some files are not stored yet. They stay on this device.', yes: 'Stop and sign out', look: 'danger' })) return;
  leave('You are signed out. Files that you saved stay in the Downloads folder of this device.');
}
let lastTouch = Date.now();
const touched = () => { lastTouch = Date.now(); };
['pointerdown', 'pointermove', 'keydown', 'wheel', 'touchstart'].forEach(kind => addEventListener(kind, touched, { passive: true, capture: true }));
function checkIdle() {
  if (token && Date.now() - lastTouch > IDLE && !busy()) leave('You were signed out, as nothing happened here for half an hour.');
}
const busy = () => uploads.some(one => one.state === 'going') || saving > 0;
setInterval(checkIdle, 30e3);
addEventListener('pagehide', wipe);
// Safari does not load anew while it is still bringing the page back.
addEventListener('pageshow', event => { if (event.persisted) setTimeout(() => location.reload(), 0); });
addEventListener('beforeunload', event => { if (busy()) event.preventDefault(); });

// --- What is in the drive

let items, children, latest, historyId, place, chosen, sort = { by: 'name', down: false }, tiles = false, loading, usage, pictures, stop, saving = 0;
let catching, places, listed, wishes, wishTimer, more;
function forgetDrive() {
  stop?.abort();
  for (const picture of pictures?.values() ?? []) if (picture.url) URL.revokeObjectURL(picture.url);
  items = new Map(); children = new Map(); pictures = new Map(); chosen = new Set();
  uploads.splice(0); usage = undefined; latest = historyId = catching = undefined; loading = null; saving = 0;
  place = { at: 'files', id: null }; places = [place]; listed = []; wishes = new Map();
  clearTimeout(wishTimer); watching.disconnect(); more?.disconnect();
}
function put(item) {
  take(item.id);
  items.set(item.id, item);
  const key = item.parent ?? '';
  if (!children.has(key)) children.set(key, new Set());
  children.get(key).add(item.id);
}
function take(id) {
  const old = items.get(id);
  if (!old) return;
  children.get(old.parent ?? '')?.delete(id);
  items.delete(id);
}
const inside = parent => [...children.get(parent ?? '') ?? []].map(id => items.get(id));
const isMedia = item => !item.dir && item.sound && /^(image|video)\//.test(item.kind);
/** What has lost its folder would be nowhere to be seen. */
const top = () => [...items.values()].filter(item => !item.parent || !items.has(item.parent));

function olderCopy() {
  leave('The server shows an older copy of your drive than a moment ago, for example after a restore. Ask whoever runs it, then sign in again.');
}
/** Reads the whole list. Only once all of it is there, changes are asked for from where it began. */
async function readAll() {
  const signal = stop.signal, before = new Set(items.keys());
  let after = '', begin, count = 0;
  loading = { count };
  for (let part = 0; part < 5000; part++) {
    const sealed = await api('GET', `nodes/list${after ? `?after=${encodeURIComponent(after)}` : ''}`, { how: 'bytes', signal });
    const read = await work('list', sealed);
    signal.throwIfAborted();
    historyId ??= read.history;
    if (historyId !== read.history || read.latest < (begin ?? latest ?? 0)) return olderCopy();
    begin ??= read.latest;
    read.items.forEach(item => { put(item); before.delete(item.id); });
    count += read.items.length;
    loading = { count };
    if (read.next && read.next === after) throw new Error('The list of your files never ends. Something is wrong with the server.');
    after = read.next;
    show();
    if (!after) break;
  }
  before.forEach(take);
  latest = begin;
  loading = null;
}
/**
 * Brings what is known up to date, and reads everything first if nothing is yet. One at a time, and once more for
 * whoever asks meanwhile. So whoever waits for it knows of each file there was when they asked.
 */
function catchUp() {
  const before = catching, mine = stop;
  const mineOnly = () => mine.signal.throwIfAborted();
  return catching = (async () => {
    await before?.catch(() => {});
    mineOnly();
    if (latest === undefined) await readAll();
    for (let round = 0; round < 1000; round++) {
      const answer = await api('GET', `sync/changes?since=${latest}&limit=1000`, { how: 'json' });
      mineOnly();
      const numbers = answer.events.map(event => event.seq_id);
      const grows = numbers.every((number, at) => Number.isSafeInteger(number) && number > (at ? numbers[at - 1] : latest));
      if (!Number.isSafeInteger(answer.latest_seq) || answer.latest_seq < latest || (answer.history_id ?? NOBODY) !== historyId || !grows) return olderCopy();
      if (!numbers.length) break;
      const ids = [...new Set(answer.events.map(event => event.node_id))];
      if (ids.length > 200) {
        await readAll();
        continue;
      }
      for (let at = 0; at < ids.length; at += AT_ONCE) {
        await Promise.all(ids.slice(at, at + AT_ONCE).map(async id => {
          try {
            const node = await api('GET', `nodes/${id}`, { how: 'text' }), plain = JSON.parse(node);
            if (plain.id !== id) throw new Error('The server answered with something else.');
            if (plain.deleted_at) return take(id);
            const old = items.get(id), item = await work('item', node);
            mineOnly();
            put(item);
            if (old && old.version !== item.version) forgetPicture(id);
          } catch (error) {
            if (error.status !== 404) throw error;
            take(id);
          }
        }));
      }
      latest = numbers.at(-1);
      if (latest >= answer.latest_seq) break;
    }
    readUsage();
  })();
}
async function refresh() {
  await catchUp();
  if (token) show();
}
async function readUsage() {
  usage = await api('GET', 'usage', { how: 'json' }).catch(() => usage);
  const room = document.querySelector('.room');
  if (room && usage) room.replaceChildren(...roomInside());
}
function roomInside() {
  const used = usage.used_bytes ?? usage.stored_bytes ?? 0, most = usage.limit_bytes ?? (usage.free_bytes !== undefined && usage.free_bytes !== null ? used + usage.free_bytes : null);
  const fill = el('i');
  fill.style.width = most ? `${Math.min(100, Math.max(1, used / most * 100))}%` : '0';
  return [most && el('div', { class: 'bar' }, fill), el('span', { class: 'small' }, most ? `${bytes(used)} of ${bytes(most)} used` : `${bytes(used)} used`)];
}
setInterval(() => { if (token && !document.hidden && !loading) refresh().catch(() => {}); }, 60e3);
document.addEventListener('visibilitychange', () => {
  checkIdle();
  if (token && !document.hidden && !loading) refresh().catch(() => {});
});

// --- The drive on the page

const fileInput = el('input', { type: 'file', multiple: true, hidden: true, onchange: () => { addFiles([...fileInput.files].map(file => ({ file, path: [] }))); fileInput.value = ''; } });
function drive() {
  forgetDrive();
  stop = new AbortController();
  nameDevice().catch(() => {});
  const link = (at, label, picture) => el('button', { type: 'button', class: 'place', 'data-at': at, onclick: () => go({ at, id: null }) }, icon(picture), label);
  const searching = el('input', { type: 'search', placeholder: 'Search in Drive', 'aria-label': 'Search in Drive', autocomplete: 'off', spellcheck: 'false', oninput: () => {
    const typed = searching.value.trim();
    if (typed) go({ at: 'search', text: typed, from: place.at === 'search' ? place.from : place }, true);
    else if (place.at === 'search') go(place.from, true);
  } });
  app.replaceChildren(el('div', { class: 'drive' },
    el('nav', { class: 'side', 'aria-label': 'Places' },
      el('div', { class: 'brand' }, logo(34), 'OpsDesk Drive'),
      el('button', { type: 'button', class: 'button main new', onclick: event => newMenu(event.currentTarget) }, icon('plus'), 'New'),
      link('files', 'My Drive', 'drive'), link('photos', 'Photos', 'photos'), link('trash', 'Trash', 'trash'),
      el('div', { class: 'room' })),
    el('header', { class: 'top' }, el('label', { class: 'search' }, icon('search', 20), searching),
      el('button', { type: 'button', class: 'button end', title: `Signed in as ${typedName}`, onclick: signOut }, icon('out', 20), 'Sign out')),
    el('main', { class: 'content', tabindex: '-1' })), fileInput);
  history.replaceState({ place: 0 }, '', location.pathname);
  loading = { count: 0 };
  show();
  const read = () => refresh().catch(error => { if (token) { loading = null; show(); say(error.message, 'Try again', read); } });
  read();
  readUsage();
}
function go(where, quietly) {
  place = { at: where.at, id: where.id ?? null, text: where.text, from: where.from };
  // The address stays the same, and the browser's history only gets a number, so that neither tells anything.
  const now = history.state?.place ?? 0;
  if (quietly) places[now] = place;
  else {
    places = [...places.slice(0, now + 1), place];
    history.pushState({ place: now + 1 }, '');
  }
  chosen.clear();
  if (place.at !== 'search') { const box = document.querySelector('.search input'); if (box) box.value = ''; }
  document.querySelector('.content')?.scrollTo(0, 0);
  show();
}
addEventListener('popstate', event => {
  if (!token) return;
  [...closers].forEach(close => close());
  place = places[event.state?.place] ?? { at: 'files', id: null };
  const searching = document.querySelector('.search input');
  if (searching) searching.value = place.text ?? '';
  chosen.clear();
  show();
});

function show() {
  const main = document.querySelector('.content');
  if (!main) return;
  if (place.at === 'files' && place.id && !items.has(place.id) && !loading) place = { at: 'files', id: null };
  document.querySelectorAll('.place').forEach(one => {
    if (one.dataset.at === (place.at === 'search' ? '' : place.at)) one.setAttribute('aria-current', 'page'); else one.removeAttribute('aria-current');
  });
  const at = main.scrollTop;
  more?.disconnect();
  if (place.at === 'photos') showPhotos(main);
  else if (place.at === 'trash') showTrash(main);
  else showFiles(main);
  main.scrollTop = at;
}
const loadingLine = () => loading && el('p', { class: 'progress' }, `Opening your files: ${loading.count.toLocaleString()} so far…`);

const compare = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' }).compare;
function sorted(list) {
  const by = { name: (a, b) => compare(a.name, b.name), changed: (a, b) => a.changed - b.changed, size: (a, b) => a.size - b.size }[sort.by];
  return list.sort((a, b) => b.dir - a.dir || (sort.down ? -1 : 1) * by(a, b) || compare(a.name, b.name));
}
function pathTo(id) {
  const up = [];
  for (let item = items.get(id); item && up.length < 200; item = items.get(item.parent)) up.unshift(item);
  return up;
}
function showFiles(main) {
  const searching = place.at === 'search';
  if (searching) {
    const words = place.text.toLowerCase().split(/\s+/);
    listed = sorted([...items.values()].filter(item => { const name = item.name.toLowerCase(); return words.every(word => name.includes(word)); }));
  } else listed = sorted(place.id ? inside(place.id) : top());
  for (const id of chosen) if (!items.has(id)) chosen.delete(id);
  const head = el('div', { class: 'head' });
  const fillHead = () => head.replaceChildren(...(chosen.size ? [chosenBar()] : [
    searching ? el('h1', { class: 'path' }, things(listed.length, 'result')) : el('div', { class: 'path', role: 'navigation', 'aria-label': 'Folders' },
      el('button', { type: 'button', onclick: () => go({ at: 'files', id: null }) }, 'My Drive'),
      pathTo(place.id).flatMap(folder => [el('span', { 'aria-hidden': 'true' }, '›'), el('button', { type: 'button', onclick: () => go({ at: 'files', id: folder.id }) }, folder.name)])),
    round(tiles ? 'Show as a list' : 'Show as tiles', tiles ? 'list' : 'grid', () => { tiles = !tiles; show(); })]));
  const choose = (item, on, face) => {
    on ? chosen.add(item.id) : chosen.delete(item.id);
    face.classList.toggle('chosen', on);
    fillHead();
  };
  fillHead();
  const box = tiles ? el('div', { class: 'grid' }) : el('div', { class: 'rows' });
  const draw = (item, at) => tiles ? tile(item, choose) : row(item, choose, at);
  const parts = [head, loadingLine()];
  if (!tiles && listed.length) {
    const column = (by, label) => el('button', { type: 'button', onclick: () => { sort = { by, down: sort.by === by && !sort.down }; show(); } }, label + (sort.by === by ? (sort.down ? ' ↓' : ' ↑') : ''));
    parts.push(el('div', { class: 'cols' }, el('span'), column('name', 'Name'), column('changed', 'Changed'), column('size', 'Size'), el('span')));
  }
  if (listed.length) parts.push(box);
  else if (!loading) parts.push(searching
    ? el('div', { class: 'empty' }, icon('search', 56), el('h2', {}, 'Nothing found'), el('p', {}, 'Only names are searched here. The apps also find photos by what they show.'))
    : el('div', { class: 'empty' }, icon('upload', 56), el('h2', {}, place.id ? 'This folder is empty' : 'Your drive is empty'), el('p', {}, phone ? 'Add files with the button below.' : 'Drop files here, or choose them.'), button('Upload files', () => fileInput.click(), { look: 'main', picture: 'upload' })));
  main.replaceChildren(...parts.filter(Boolean));
  addAsItScrolls(main, box, listed, draw);
}
/** So that a folder with thousands of files shows at once. */
function addAsItScrolls(main, box, list, draw) {
  let at = 0;
  const end = el('div', { 'aria-hidden': 'true' });
  const add = () => { box.append(...list.slice(at, at + SHOWN_AT_ONCE).map(draw)); at += SHOWN_AT_ONCE; };
  add();
  if (at >= list.length) return;
  main.append(end);
  more = new IntersectionObserver(seen => {
    if (!seen.some(one => one.isIntersecting)) return;
    add();
    if (at >= list.length) { more.disconnect(); end.remove(); }
  }, { root: main, rootMargin: '1500px' });
  more.observe(end);
}
function openItem(item) {
  if (item.dir) go({ at: 'files', id: item.id });
  else viewer(item, listed.filter(one => !one.dir));
}
const pictureOf = (item, size) => {
  if (!isMedia(item)) return kindIcon(item, size);
  const face = el('span', { class: 'kind' }, kindIcon(item, size));
  wantPicture(item, url => face.replaceChildren(el('img', { class: 'small-picture', src: url, alt: '' })), face);
  return face;
};
function row(item, choose, at) {
  const tick = el('input', { type: 'checkbox', 'aria-label': `Choose ${item.name}`, checked: chosen.has(item.id), onclick: event => {
    if (event.shiftKey && row.last !== undefined) {
      const [from, to] = [row.last, at].sort((a, b) => a - b);
      listed.slice(from, to + 1).forEach(one => tick.checked ? chosen.add(one.id) : chosen.delete(one.id));
      row.last = at;
      return show();
    }
    row.last = at;
    choose(item, tick.checked, made);
  } });
  const details = item.dir ? when(item.changed) : `${when(item.changed)} · ${bytes(item.size)}`;
  const made = el('div', { class: `row${chosen.has(item.id) ? ' chosen' : ''}`, oncontextmenu: event => { event.preventDefault(); itemMenu(item, event.clientX, event.clientY); } },
    el('label', { class: 'tick' }, tick),
    el('button', { type: 'button', class: 'name', onclick: () => openItem(item), title: item.name }, pictureOf(item, 28), el('span', {}, el('b', {}, item.name), el('small', {}, details))),
    el('span', { class: 'meta' }, when(item.changed)), el('span', { class: 'meta' }, item.dir ? '' : bytes(item.size)),
    round(`More for ${item.name}`, 'more', event => menuAt(event.currentTarget, item)));
  return made;
}
function tile(item, choose) {
  const face = el('button', { type: 'button', class: 'face', 'aria-label': item.name, onclick: () => openItem(item) }, kindIcon(item, 62));
  if (isMedia(item)) wantPicture(item, url => face.replaceChildren(el('img', { src: url, alt: '' })), face);
  const tick = el('input', { type: 'checkbox', 'aria-label': `Choose ${item.name}`, checked: chosen.has(item.id), onclick: () => choose(item, tick.checked, made) });
  const made = el('div', { class: `tile${chosen.has(item.id) ? ' chosen' : ''}`, oncontextmenu: event => { event.preventDefault(); itemMenu(item, event.clientX, event.clientY); } },
    face, el('div', { class: 'foot' }, el('b', { title: item.name }, item.name), round(`More for ${item.name}`, 'more', event => menuAt(event.currentTarget, item))),
    el('label', { class: 'tick' }, tick));
  return made;
}
function chosenBar() {
  const all = [...chosen].map(id => items.get(id)).filter(Boolean);
  return el('div', { class: 'chosen-bar' }, round('Choose none', 'close', () => { chosen.clear(); show(); }), el('b', {}, `${all.length} chosen`),
    all.every(item => !item.dir && item.sound) && button('Save', () => saveSeveral(all), { picture: 'save', title: 'Save on this device' }),
    all.every(item => item.sound) && button('Move', () => move(all), { picture: 'move', title: 'Move to another folder' }),
    button('Move to trash', () => toTrash(all), { picture: 'trash', title: 'Move to trash' }));
}

// --- Menus

function menu(x, y, choices, from) {
  document.querySelector('.menu')?.remove();
  const close = () => { closers.delete(close); box.remove(); removeEventListener('pointerdown', outside, true); removeEventListener('keydown', keys, true); from?.focus?.(); };
  const outside = event => { if (!box.contains(event.target)) close(); };
  const keys = event => {
    const all = [...box.children], at = all.indexOf(document.activeElement);
    if (event.key === 'Escape') close();
    else if (event.key === 'ArrowDown') all[(at + 1) % all.length].focus();
    else if (event.key === 'ArrowUp') all[(at - 1 + all.length) % all.length].focus();
    else return;
    event.preventDefault(); event.stopPropagation();
  };
  const box = el('div', { class: 'menu', role: 'menu' }, choices.filter(Boolean).map(([label, picture, run]) =>
    el('button', { type: 'button', role: 'menuitem', onclick: () => { close(); run(); } }, icon(picture, 20), label)));
  document.body.append(box);
  const size = box.getBoundingClientRect();
  box.style.left = `${Math.max(8, Math.min(x, innerWidth - size.width - 8))}px`;
  box.style.top = `${Math.max(8, Math.min(y, innerHeight - size.height - 8))}px`;
  box.firstChild.focus();
  closers.add(close);
  addEventListener('pointerdown', outside, true); addEventListener('keydown', keys, true);
}
function itemMenu(item, x, y, from) {
  menu(x, y, [
    item.dir ? ['Open', 'drive', () => openItem(item)] : item.sound && ['Save on this device', 'save', () => saveOne(item)],
    item.sound && ['Rename', 'rename', () => rename(item)],
    item.sound && ['Move to folder', 'move', () => move([item])],
    ['Move to trash', 'trash', () => toTrash([item])]], from);
}
function menuAt(from, item) {
  const box = from.getBoundingClientRect();
  itemMenu(item, box.right - 190, box.bottom + 4, from);
}
function newMenu(from) {
  const box = from.getBoundingClientRect();
  menu(box.left, box.bottom + 6, [['Upload files', 'upload', () => fileInput.click()], ['New folder', 'drive', newFolder]], from);
}

// --- Changing things

const now = () => Math.floor(Date.now() / 1000);
const here = () => place.at === 'files' ? place.id : null;
const isThere = parent => { if (parent && !items.has(parent)) throw new Error('This folder is not there any more.'); };
const sameName = (parent, name, dir) => inside(parent).find(item => item.dir === dir && item.name.trim().toLowerCase() === name.trim().toLowerCase());
const cleanName = name => name.replace(/[\u0000-\u001f\u007f/\\]/g, '_').trim();
async function tried(run) {
  try { return await run(); } catch (error) { if (token) say(error.message); }
}
async function makeFolder(name, parent) {
  await catchUp();
  isThere(parent);
  const there = sameName(parent, name, true);
  if (there) return there.id;
  const commit = await work('folder', name, parent ?? undefined, now());
  await api('POST', 'nodes', { body: commit });
  await catchUp();
  return JSON.parse(commit).id;
}
async function newFolder() {
  const typed = await ask({ title: 'New folder', yes: 'Create', value: '', label: 'Name' });
  if (!typed) return;
  await tried(async () => {
    if (place.at !== 'files') go({ at: 'files', id: null });
    await catchUp();
    if (sameName(here(), typed, true)) throw new Error('There is a folder with this name already.');
    await makeFolder(cleanName(typed), here());
    show();
  });
}
async function rename(item) {
  const typed = await ask({ title: `Rename ${item.dir ? 'folder' : 'file'}`, yes: 'Rename', value: item.name, label: 'Name' });
  if (!typed || typed === item.name) return;
  await tried(async () => {
    await catchUp();
    // Another device may have moved it meanwhile.
    item = items.get(item.id);
    if (!item) throw new Error('It is not there any more.');
    const name = cleanName(typed), twin = [true, false].map(dir => sameName(item.parent, name, dir)).find(one => one && one.id !== item.id);
    if (twin) throw new Error('There is something with this name already.');
    const node = await api('GET', `nodes/${item.id}`, { how: 'text' });
    await api('POST', 'nodes', { body: await work('rename', node, item.id, name, item.parent ?? undefined, now()) })
      .catch(error => { throw error.status === 409 ? new Error('Another device just changed it. Try again.') : error; });
    await refresh();
  });
}
/** Lets somebody walk through the folders. Gives the id of one, `''` for the top, or `null` if it was left. */
function askFolder(title, without) {
  return new Promise(done => {
    let at = here(), answer = null;
    const where = el('div', { class: 'path' }), list = el('div', { class: 'pick' });
    const yes = button('Move here', () => { answer = at ?? ''; box.close(); }, { look: 'main' });
    const fill = () => {
      where.replaceChildren(el('button', { type: 'button', onclick: () => { at = null; fill(); } }, 'My Drive'),
        ...pathTo(at).flatMap(folder => [el('span', { 'aria-hidden': 'true' }, '›'), el('button', { type: 'button', onclick: () => { at = folder.id; fill(); } }, folder.name)]));
      const folders = (at ? inside(at) : top()).filter(item => item.dir && item.sound && !without.has(item.id)).sort((a, b) => compare(a.name, b.name));
      list.replaceChildren(...folders.map(folder => el('button', { type: 'button', onclick: () => { at = folder.id; fill(); list.querySelector('button')?.focus(); } }, kindIcon(folder, 24), el('span', {}, folder.name))));
      if (!folders.length) list.append(el('p', { class: 'small' }, 'No folders in here'));
    };
    const box = el('dialog', { onclose: () => { box.remove(); done(answer); }, 'aria-label': title }, el('div', { class: 'ask' }, el('h2', {}, title), where, list, el('div', { class: 'buttons' }, button('Cancel', () => box.close()), yes)));
    fill();
    document.body.append(box);
    box.showModal();
  });
}
async function move(list) {
  const to = await askFolder(list.length === 1 ? `Move “${list[0].name}”` : `Move ${things(list.length)}`, new Set(list.map(item => item.id)));
  if (to === null) return;
  const parent = to || null;
  let moved = 0;
  await tried(async () => {
    try {
      for (const item of list) {
        if ((item.parent ?? null) === parent) continue;
        await catchUp();
        isThere(parent);
        // Another device could have moved that folder into this one meanwhile.
        if (pathTo(parent).some(folder => folder.id === item.id)) throw new Error('A folder cannot go into itself.');
        if (sameName(parent, item.name, true) || sameName(parent, item.name, false)) throw new Error(`There is something called “${item.name}” already.`);
        const node = await api('GET', `nodes/${item.id}`, { how: 'text' });
        await api('POST', 'nodes', { body: await work('rename', node, item.id, item.name, parent ?? undefined, now()) })
          .catch(error => { throw error.status === 409 ? new Error('Another device just changed it. Try again.') : error; });
        moved++;
      }
    } finally {
      chosen.clear();
      await refresh();
    }
    if (moved) say(`Moved to “${parent ? items.get(parent)?.name ?? 'the folder' : 'My Drive'}”`);
  });
}
function withInside(list) {
  const all = [...list], seen = new Set(list.map(item => item.id));
  for (let at = 0; at < all.length; at++) for (const item of inside(all[at].id)) if (!seen.has(item.id)) { seen.add(item.id); all.push(item); }
  return all;
}
async function toTrash(list) {
  const all = withInside(list);
  if (all.length > list.length + 20 && !await ask({ title: `Move ${things(all.length)} to the trash?`, yes: 'Move to trash' })) return;
  await tried(async () => {
    // The innermost first, so that stopping halfway leaves nothing without its folder.
    for (const item of all.reverse()) await api('DELETE', `nodes/${item.id}`).catch(error => { if (error.status !== 404) throw error; });
    chosen.clear();
    await refresh();
    say(list.length === 1 ? `“${list[0].name}” is in the trash` : `${things(list.length)} are in the trash`, 'Undo', () => tried(() => restore(list)));
  });
}
async function restore(list) {
  for (const item of list) await api('POST', `trash/${item.id}/restore?contents=true`);
  await refresh();
  say(list.length === 1 ? 'It is back where it was' : 'They are back where they were');
}
function showTrash(main) {
  const body = el('div', { class: 'rows' });
  main.replaceChildren(el('div', { class: 'head' }, el('h1', { class: 'path' }, 'Trash')), el('p', { class: 'progress' }, 'To delete something for good, use the app.'), body);
  const was = place;
  tried(async () => {
    const trash = await api('GET', 'trash', { how: 'json' });
    const gone = new Set(trash.map(node => node.id)), list = [];
    // What was in a folder comes back with the folder.
    for (const node of trash.filter(node => !node.parent_id || !gone.has(node.parent_id)).slice(0, 2000)) {
      const until = when(node.expires_at);
      list.push({ ...await work('trashItem', JSON.stringify({ ...node, chunks: [], updated_at: node.deleted_at })), until: until ? `Until ${until}` : 'Stays until you delete it' });
    }
    if (place !== was) return;
    if (!list.length) return body.replaceChildren(el('div', { class: 'empty' }, icon('trash', 56), el('h2', {}, 'The trash is empty')));
    body.replaceChildren(...list.map(item => el('div', { class: 'row' }, el('span'),
      el('span', { class: 'name', title: item.name }, kindIcon(item), el('span', {}, el('b', {}, item.name), el('small', {}, item.until))),
      el('span', { class: 'meta' }, item.until), el('span', { class: 'meta' }, item.dir ? '' : bytes(item.size)),
      round(`Restore ${item.name}`, 'restore', () => tried(() => restore([item]).then(show))))));
  });
}

// --- Small pictures

const watching = new IntersectionObserver(seen => {
  for (const one of seen) {
    if (!one.isIntersecting) continue;
    watching.unobserve(one.target);
    const wish = one.target.wish;
    if (!wish) continue;
    const have = pictures.get(wish.id);
    if (have?.url) wish.use(have.url);
    else if (!have) { if (!wishes.has(wish.id)) wishes.set(wish.id, []); wishes.get(wish.id).push(wish.use); }
  }
  clearTimeout(wishTimer);
  if (wishes.size) wishTimer = setTimeout(getPictures, 40);
}, { rootMargin: '400px' });
function wantPicture(item, use, face) {
  const have = pictures.get(item.id);
  if (have?.url) return use(have.url);
  if (have) return;
  face.wish = { id: item.id, use };
  watching.observe(face);
}
function forgetPicture(id) {
  const old = pictures.get(id);
  if (old?.url) URL.revokeObjectURL(old.url);
  pictures.delete(id);
}
async function getPictures() {
  const batch = [...wishes].slice(0, 100);
  batch.forEach(([id]) => wishes.delete(id));
  if (wishes.size) setTimeout(getPictures, 0);
  const mine = pictures;
  try {
    const sealed = await api('POST', 'photo-previews', { body: { ids: batch.map(([id]) => id) }, how: 'bytes', signal: stop.signal, tries: 3 });
    const found = new Map(await work('previews', sealed));
    if (mine !== pictures) return;
    for (const [id, uses] of batch) {
      const picture = found.get(id);
      const url = picture && URL.createObjectURL(new Blob([picture], { type: 'image/jpeg' }));
      pictures.set(id, { url });
      if (url) uses.forEach(use => use(url));
    }
  } catch { /* they stay as they are, and are asked for when they are seen again */ }
}

// --- Photos

const month = new Intl.DateTimeFormat(undefined, { month: 'long', year: 'numeric', timeZone: 'UTC' });
function showPhotos(main) {
  const time = item => item.dated ?? item.added;
  const all = [...items.values()].filter(isMedia).sort((a, b) => time(b) - time(a));
  const head = el('div', { class: 'head' }, el('h1', { class: 'path' }, 'Photos'), button('Add photos', () => photoInput.click(), { picture: 'plus' }));
  if (!all.length) {
    return main.replaceChildren(head, loadingLine() || el('div', { class: 'empty' }, icon('photos', 56), el('h2', {}, 'No photos yet'), el('p', {}, 'Photos and videos in your drive show here, sorted by month.')));
  }
  main.replaceChildren(...[head, loadingLine()].filter(Boolean));
  const months = new Map();
  for (const item of all) {
    const label = month.format(new Date(time(item) * 1000));
    if (!months.has(label)) months.set(label, []);
    months.get(label).push(item);
  }
  const draw = ([label, list]) => el('section', { class: 'month' }, el('h2', {}, label), el('div', { class: 'photos' }, list.map(item => {
    const face = el('button', { type: 'button', class: 'photo', 'aria-label': item.name, title: item.name, onclick: () => viewer(item, all) }, icon('photos', 30));
    wantPicture(item, url => {
      const film = item.kind.startsWith('video/') && icon('play', 22);
      if (film) film.setAttribute('class', 'film');
      face.replaceChildren(...[el('img', { src: url, alt: '' }), film].filter(Boolean));
    }, face);
    return face;
  })));
  const box = el('div');
  main.append(box);
  const list = [...months];
  let at = 0;
  const end = el('div');
  const add = () => { for (let drawn = 0; at < list.length && drawn < 400; at++) { box.append(draw(list[at])); drawn += list[at][1].length; } };
  add();
  if (at >= list.length) return;
  main.append(end);
  more = new IntersectionObserver(seen => { if (seen.some(one => one.isIntersecting)) { add(); if (at >= list.length) more.disconnect(); } }, { root: main, rootMargin: '2000px' });
  more.observe(end);
}
const photoInput = el('input', { type: 'file', accept: 'image/*,video/*', multiple: true });
photoInput.addEventListener('change', async () => {
  const files = [...photoInput.files], mine = stop;
  photoInput.value = '';
  if (!files.length) return;
  say('This is not a backup. Only what you choose here is stored. Keep this page open until it is done.');
  await tried(async () => {
    const camera = await makeFolder('Camera', null);
    if (stop === mine) addFiles(files.map(file => ({ file, path: [], photo: true })), camera);
  });
});

// --- Reading files

/** Fetches ahead, opens in order, and hands out each piece. Throws if the file is not whole. */
async function readFile(item, { signal, progress, begin, use }) {
  const node = await api('GET', `nodes/${item.id}`, { how: 'text', signal });
  const file = await work('read', node, item.id);
  try {
    await begin?.(file);
    const ahead = [];
    let next = 0, done = 0;
    while (next < file.pieces.length || ahead.length) {
      while (ahead.length < AT_ONCE && next < file.pieces.length) {
        const coming = api('GET', `blobs/${file.pieces[next++]}`, { how: 'bytes', signal });
        coming.catch(() => {});
        ahead.push(coming);
      }
      const piece = await work('piece', file.file, await ahead.shift());
      signal?.throwIfAborted();
      done += piece.byteLength;
      await use(piece);
      progress?.(done, file.size);
    }
    if (!await work('isWhole', file.file)) throw new Error('This file is damaged. Nothing was saved.');
    return file;
  } finally {
    if (worker) work('close', file.file).catch(() => {});
  }
}
async function readWhole(item, { most, ...options }) {
  const pieces = [];
  options.begin = file => { if (file.size > most) throw new Error('This file is too large for this browser.'); };
  const file = await readFile(item, { ...options, use: piece => { pieces.push(piece); } });
  return { ...file, pieces };
}
function saveBlob(blob, name) {
  const url = URL.createObjectURL(blob);
  savedUrls.add(url);
  const link = el('a', { href: url, download: name });
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => { URL.revokeObjectURL(url); savedUrls.delete(url); }, 60e3);
}
const PLAIN = { type: 'application/octet-stream' };
async function saveOne(item, have) {
  const name = cleanName(item.name) || 'file';
  const direct = 'showSaveFilePicker' in window && item.size > 20 * PIECE;
  if (!direct && item.size > LARGEST_SAVED) return say('This file is too large for this browser. Use Chrome or Edge, or the app.');
  if (have) return saveBlob(new Blob([have], PLAIN), name);
  let target;
  if (direct) {
    try { target = await (await showSaveFilePicker({ suggestedName: name })).createWritable(); } catch { return; }
  }
  const line = transfer(`Saving ${item.name}`);
  const cancel = new AbortController();
  line.cancel = () => cancel.abort();
  saving++;
  try {
    const options = { signal: AbortSignal.any([cancel.signal, stop.signal]), progress: (done, all) => line.at(done / all) };
    if (target) {
      await readFile(item, { ...options, use: piece => target.write(piece) });
      await target.close();
    } else {
      const { pieces } = await readWhole(item, { ...options, most: LARGEST_SAVED });
      saveBlob(new Blob(pieces, PLAIN), name);
    }
    line.finish('Saved');
  } catch (error) {
    await target?.abort().catch(() => {});
    line.fail(cancel.signal.aborted ? 'Cancelled' : error.message);
  } finally {
    saving = Math.max(0, saving - 1);
  }
}
async function saveSeveral(list) {
  chosen.clear();
  show();
  for (const item of list) { await saveOne(item); await sleep(300); }
}

// --- Looking at one file

const SAFE_PICTURES = ['image/jpeg', 'image/png', 'image/gif', 'image/webp', 'image/avif', 'image/bmp'];
const SAFE_MEDIA = ['video/mp4', 'video/quicktime', 'video/webm', 'video/x-matroska', 'video/3gpp', 'audio/mpeg', 'audio/mp4', 'audio/aac', 'audio/wav', 'audio/x-wav', 'audio/flac', 'audio/ogg', 'audio/opus', 'audio/webm'];
const TEXT = /^text\/|json$|xml$|javascript$|x-sh$|yaml$|toml$/;
async function pictureAt(url) {
  const picture = el('img', { src: url, alt: '' });
  await picture.decode();
  return picture;
}
function viewer(item, list) {
  [...closers].forEach(close => close());
  const from = document.activeElement;
  let at = Math.max(0, list.findIndex(one => one.id === item.id)), cancel, url, shown;
  const title = el('b'), stage = el('div', { class: 'stage' });
  const close = () => { closers.delete(close); cancel?.abort(); if (url) URL.revokeObjectURL(url); shown = undefined; removeEventListener('keydown', keys); box.remove(); from?.focus?.(); };
  const turn = by => { if (list[at + by]) { at += by; open(); } };
  const keys = event => {
    if (document.querySelector('dialog[open], .menu')) return;
    if (event.key === 'Escape') close();
    else if (event.key === 'ArrowLeft') turn(-1);
    else if (event.key === 'ArrowRight') turn(1);
  };
  const box = el('div', { class: 'viewer', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'File' },
    el('header', {}, round('Close', 'close', close), title,
      round('Save on this device', 'save', () => saveOne(list[at], shown)), round('Move to trash', 'trash', async () => { const gone = list[at]; close(); await toTrash([gone]); })),
    stage);
  let fromX;
  stage.addEventListener('touchstart', event => { fromX = event.touches.length === 1 ? event.touches[0].clientX : undefined; }, { passive: true });
  stage.addEventListener('touchend', event => { const by = event.changedTouches[0].clientX - fromX; if (Math.abs(by) > 60) turn(by > 0 ? -1 : 1); });
  const arrows = () => [list[at - 1] && round('The one before', 'back', () => turn(-1), { class: 'round turn-page before' }), list[at + 1] && round('The next one', 'forward', () => turn(1), { class: 'round turn-page after' })].filter(Boolean);
  const fill = (...inside) => stage.replaceChildren(...inside, ...arrows());
  const instead = (text, ...buttons) => fill(el('div', { class: 'wait' }, kindIcon(list[at], 76), el('p', {}, text), ...buttons));
  const saveIt = () => button('Save on this device', () => saveOne(list[at], shown), { look: 'main', picture: 'save' });
  async function open() {
    cancel?.abort();
    cancel = new AbortController();
    if (url) URL.revokeObjectURL(url);
    url = shown = undefined;
    const item = list[at], signal = cancel.signal, kind = item.kind;
    title.textContent = item.name;
    if (!item.sound) return instead('This file cannot be opened. Its details are damaged, or were not made by your apps.');
    const picture = kind.startsWith('image/'), text = TEXT.test(kind) && kind !== 'image/svg+xml';
    const plays = SAFE_MEDIA.includes(kind);
    if (!(picture || text || plays) || item.size > LARGEST_SHOWN) {
      return instead(item.size > LARGEST_SHOWN ? `This file is too large to show here (${bytes(item.size)}).` : 'This kind of file cannot be shown here.', saveIt());
    }
    const fillBar = el('i'), small = pictures.get(item.id)?.url;
    fill(el('div', { class: 'wait' }, small ? el('img', { src: small, alt: '', class: 'small-picture' }) : el('i', { class: 'turn' }), el('div', { class: 'bar' }, fillBar)));
    try {
      const { pieces } = await readWhole(item, { most: LARGEST_SHOWN, signal: AbortSignal.any([signal, stop.signal]), progress: (done, all) => { fillBar.style.width = `${done / all * 100}%`; } });
      if (signal.aborted) return;
      shown = new Blob(pieces);
      if (picture) {
        // The kind comes from the name or from whoever stored it. Only kinds that cannot carry a program are shown.
        if (SAFE_PICTURES.includes(kind)) {
          url = URL.createObjectURL(new Blob([shown], { type: kind }));
          try {
            const face = await pictureAt(url);
            if (!signal.aborted) fill(face);
            return;
          } catch { /* like the others below */ }
        }
        if (signal.aborted) return;
        return small ? fill(el('div', { class: 'wait' }, el('img', { src: small, alt: '' }), el('p', {}, 'This browser cannot open the original, so this is the small picture.'), saveIt()))
          : instead('This browser cannot show this picture.', saveIt());
      }
      if (text) {
        const start = await shown.slice(0, LARGEST_TEXT).text();
        return fill(el('pre', { tabindex: '0' }, start + (shown.size > LARGEST_TEXT ? '\n\n… This is the beginning. Save the file to read all of it.' : '')));
      }
      url = URL.createObjectURL(new Blob([shown], { type: kind }));
      const player = el(kind.startsWith('video/') ? 'video' : 'audio', { controls: true, src: url, autoplay: true, playsinline: true });
      player.addEventListener('error', () => { if (!signal.aborted) instead('This browser cannot play this file.', saveIt()); });
      fill(player);
    } catch (error) {
      if (!signal.aborted && token) instead(error.message, button('Try again', open, { picture: 'again' }));
    }
  }
  document.body.append(box);
  closers.add(close);
  addEventListener('keydown', keys);
  box.querySelector('button').focus();
  open();
}

// --- Storing files

const uploads = [];
let transfers, uploading;
function transfer(label) {
  if (!transfers?.isConnected) {
    const list = el('ul');
    const title = el('span', {}, 'Transfers');
    transfers = el('section', { class: 'transfers', 'aria-label': 'Transfers' }, el('header', {}, title,
      round('Hide what is done', 'close', () => { list.querySelectorAll('[data-over]').forEach(one => one.remove()); if (!list.children.length) transfers.remove(); })), list);
    document.body.append(transfers);
  }
  const fill = el('i'), state = el('small'), action = el('button', { type: 'button', onclick: () => line.cancel?.() }, 'Cancel'), bar = el('div', { class: 'bar' }, fill);
  const row = el('li', {}, el('span', { title: label }, label), el('span', {}, state, action), bar);
  transfers.querySelector('ul').append(row);
  const over = text => { row.dataset.over = ''; bar.remove(); action.remove(); state.textContent = text; };
  const line = {
    at: part => { fill.style.width = `${part * 100}%`; },
    finish: text => { over(text); setTimeout(() => { if (row.isConnected) row.remove(); if (transfers && !transfers.querySelector('li')) transfers.remove(); }, 6000); },
    fail: (text, again) => {
      over('');
      row.append(el('small', { class: 'problem' }, text));
      if (again) row.append(el('button', { type: 'button', onclick: () => { row.remove(); again(); } }, 'Try again'));
    },
  };
  return line;
}
/** `list` has each file with the names of the folders it was dropped in. */
function addFiles(list, parent = here()) {
  if (place.at === 'trash') go({ at: 'files', id: null });
  for (const { file, path, photo } of list) {
    const one = { file, path, photo, parent, state: 'waiting', line: transfer(file.name), stop: new AbortController() };
    one.line.cancel = () => { one.stop.abort(); if (one.state === 'waiting') { one.state = 'over'; one.line.fail('Cancelled'); } };
    uploads.push(one);
  }
  sendAll();
}
async function sendAll() {
  const mine = stop;
  if (uploading === mine) return;
  uploading = mine;
  let stored = 0;
  try {
    for (let one; stop === mine && (one = uploads.find(each => each.state === 'waiting'));) {
      one.state = 'going';
      try {
        let parent = one.parent;
        for (const name of one.path) parent = await makeFolder(cleanName(name) || '_', parent);
        one.line.finish(await sendOne(one, parent));
        stored++;
      } catch (error) {
        if (mine.signal.aborted) return;
        one.line.fail(one.stop.signal.aborted ? 'Cancelled' : error.message, one.stop.signal.aborted ? undefined : () => addFiles([one], one.parent));
      }
      one.state = 'over';
      if (stored % 10 === 0 || !uploads.some(each => each.state === 'waiting')) await refresh().catch(() => {});
    }
  } finally {
    if (uploading === mine) uploading = undefined;
    if (stop === mine) uploads.splice(0, uploads.length, ...uploads.filter(each => each.state === 'waiting' || each.state === 'going'));
  }
}
async function sendOne(one, parent) {
  const { file } = one, signal = AbortSignal.any([one.stop.signal, stop.signal]);
  const name = cleanName(file.name) || 'file', changed = file.lastModified, size = file.size;
  const media = /^(image|video)\//.test(file.type);
  // What a picture says about itself is at its beginning. A video is read no further than this either.
  const date = media ? await work('photoDate', file.slice(0, 16 * PIECE), name, Math.floor(changed / 1000) - new Date(changed).getTimezoneOffset() * 60) : undefined;
  await catchUp();
  isThere(parent);
  const there = !one.photo && sameName(parent, name, false);
  let digest, session;
  if (one.photo) {
    digest = await work('digest', file).catch(() => { throw new Error('The file could not be read. Was it changed or moved?'); });
    for (let look = 0; ; look++) {
      if (look > 50) throw new Error('This photo could not be stored.');
      const node = await api('GET', `nodes/${await work('photoId', digest, session)}`, { how: 'text', signal }).catch(error => { if (error.status !== 404) throw error; });
      if (!node) break;
      session = await work('lookAtPhoto', node, digest, session);
      if (session === undefined || session === null) return 'There already';
    }
  }
  const current = there && await api('GET', `nodes/${there.id}`, { how: 'text', signal });
  const writing = one.photo ? await work('writePhoto', name, parent ?? undefined, digest, session, date ?? undefined)
    : await work('write', name, parent ?? undefined, there?.id, current, date ?? undefined);
  const isSent = id => api('HEAD', `blobs/${id}`, { signal }).then(() => true, error => { if (error.status === 404) return false; throw error; });
  let committed = false;
  try {
    const going = new Set();
    let failed, sent = 0, before = one.photo;
    for (let at = 0; at < size; at += PIECE) {
      signal.throwIfAborted();
      if (failed) throw failed;
      const blob = file.slice(at, at + PIECE);
      const { sealed, place: where } = await work('seal', writing.file, blob).catch(() => { throw new Error('The file could not be read. Was it changed or moved?'); });
      // Without the first piece there is nothing to go on from, so the others need no asking.
      if (before && at === 0) before = await isSent(where);
      const store = () => api('PUT', `blobs/${where}`, { body: sealed, signal });
      const sending = (before ? isSent(where).then(there => there || store()) : store()).then(() => { sent += blob.size; one.line.at(sent / size); }, error => { failed ??= error; }).finally(() => going.delete(sending));
      going.add(sending);
      if (going.size >= AT_ONCE) await Promise.race(going);
    }
    await Promise.all(going);
    if (failed) throw failed;
    signal.throwIfAborted();
    const commit = await work('commit', writing.file);
    committed = true;
    const stored = await api('POST', 'nodes', { body: commit, how: 'json' }).catch(error => { throw error.status === 409 ? new Error('Another device changed this file meanwhile. Try again.') : error; });
    if (file.type.startsWith('image/')) await storePicture(file, writing.id, stored.contents_at).catch(() => {});
  } finally {
    if (!committed) work('close', writing.file).catch(() => {});
  }
  return there ? 'New version' : 'Stored';
}
/** A small picture for the other devices, as the apps make one. */
async function storePicture(file, id, contentsAt) {
  const whole = await createImageBitmap(file, { imageOrientation: 'from-image' });
  const scale = Math.min(1, 480 / Math.max(whole.width, whole.height));
  const canvas = el('canvas', { width: Math.max(1, Math.round(whole.width * scale)), height: Math.max(1, Math.round(whole.height * scale)) });
  const paint = canvas.getContext('2d');
  paint.fillStyle = '#fff';
  paint.fillRect(0, 0, canvas.width, canvas.height);
  paint.drawImage(whole, 0, 0, canvas.width, canvas.height);
  whole.close();
  let small;
  for (const quality of [.8, .6, .4]) {
    small = await new Promise(done => canvas.toBlob(done, 'image/jpeg', quality));
    if (small.size < 60000) break;
  }
  // Only if the photo has not been replaced since.
  await api('PUT', `photo-previews/${id}${contentsAt ? `?contents_at=${contentsAt}` : ''}`, { body: await work('sealPreview', id, await small.arrayBuffer()) });
  forgetPicture(id);
}

// Dropping files and folders on the page
let over;
const hasFiles = event => token && [...event.dataTransfer?.types ?? []].includes('Files');
addEventListener('dragover', event => {
  if (!hasFiles(event)) return;
  event.preventDefault();
  if (!over) { over = el('div', { class: 'drop' }, 'Drop to store here, encrypted'); document.body.append(over); }
});
addEventListener('dragleave', event => { if (!event.relatedTarget) { over?.remove(); over = null; } });
addEventListener('drop', async event => {
  if (!hasFiles(event)) return;
  event.preventDefault();
  over?.remove(); over = null;
  const mine = stop, entries = [...event.dataTransfer.items].map(one => one.webkitGetAsEntry?.()).filter(Boolean);
  const plain = entries.length ? [] : [...event.dataTransfer.files], photos = place.at === 'photos';
  const found = plain.map(file => ({ file, path: [] }));
  let parent = here();
  const look = async (entry, path) => {
    if (entry.isFile) return found.push({ file: await new Promise((done, failed) => entry.file(done, failed)), path });
    const reader = entry.createReader();
    for (let some; (some = await new Promise((done, failed) => reader.readEntries(done, failed))).length;) for (const one of some) await look(one, [...path, entry.name]);
  };
  await tried(async () => {
    for (const entry of entries) await look(entry, []);
    if (photos) {
      parent = await makeFolder('Camera', null);
      for (const one of found) Object.assign(one, { path: [], photo: /^(image|video)\//.test(one.file.type) });
    }
    if (stop === mine) addFiles(found, parent);
  });
});
addEventListener('keydown', event => {
  if (!token || event.target.matches?.('input, textarea') || document.querySelector('dialog[open], .viewer, .menu')) return;
  if (event.key === '/') { event.preventDefault(); document.querySelector('.search input')?.focus(); }
  if (event.key === 'Delete' && chosen.size) toTrash([...chosen].map(id => items.get(id)).filter(Boolean));
  if (event.key === 'Escape' && chosen.size) { chosen.clear(); show(); }
});

// --- Beginning

forgetDrive();
if (location.hash) history.replaceState(null, '', location.pathname);
// The cloud in the browser's tab.
const cloud = logo(100);
cloud.setAttribute('xmlns', SVG);
document.head.append(el('link', { rel: 'icon', href: URL.createObjectURL(new Blob([cloud.outerHTML], { type: 'image/svg+xml' })) }));
const begin = () => invitation ? showJoin(invitation) : showSignIn();
if (!globalThis.isSecureContext || !globalThis.WebAssembly || !AbortSignal.any) {
  door(el('div', { class: 'card' }, logo(64), el('p', {}, 'This browser cannot open your drive. Update it, or use the app.')));
} else startWorker().then(begin, () => door(el('div', { class: 'card' }, logo(64), el('p', {}, 'This browser cannot open your drive. Update it, or use the app.'))));
})();
