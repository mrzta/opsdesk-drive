// Tries the page in the browser against a real server, also through one that lies. scripts/test-web.sh starts it.
// usage: node test-web.mjs SERVER STARTING_PASSWORD BROWSER
import { createHash } from 'node:crypto';
import http from 'node:http';
import playwright from 'playwright';

const [server, code, name] = process.argv.slice(2);
const PASSWORD = 'green tea every morning';
let passed = 0, failed = 0;
const check = (what, good, seen = '') => { good ? passed++ : failed++; console.log(`${good ? 'ok  ' : 'FAIL'} ${what}${good ? '' : `: ${String(seen).slice(0, 400)}`}`); };
const sha = bytes => createHash('sha256').update(bytes).digest('hex');
const made = (seed, size) => { const out = Buffer.alloc(size); let state = seed; for (let at = 0; at < size; at++) { state = (Math.imul(state, 1664525) + 1013904223) >>> 0; out[at] = state >>> 24; } return out; };

// Passes everything on, and changes the answers that `lie` wants to.
let lie = null;
const liar = http.createServer((ask, answer) => {
  const body = [];
  ask.on('data', part => body.push(part));
  ask.on('end', async () => {
    try {
      const early = await lie?.before?.(ask, Buffer.concat(body));
      if (early) { answer.writeHead(early.status, early.headers ?? { 'content-type': 'application/json' }); return answer.end(early.body); }
      const headers = { ...ask.headers };
      delete headers.connection;
      const real = await fetch(server + ask.url, { method: ask.method, headers, body: ['GET', 'HEAD'].includes(ask.method) ? undefined : Buffer.concat(body), redirect: 'manual' });
      let bytes = Buffer.from(await real.arrayBuffer());
      bytes = await lie?.after?.(ask, bytes, real.status) ?? bytes;
      const back = Object.fromEntries([...real.headers].filter(([key]) => !['content-length', 'transfer-encoding', 'connection'].includes(key)));
      answer.writeHead(real.status, ask.method === 'HEAD' ? back : { ...back, 'content-length': bytes.length });
      answer.end(ask.method === 'HEAD' ? undefined : bytes);
    } catch (error) { answer.writeHead(502); answer.end(); }
  });
});
await new Promise(done => liar.listen(0, '127.0.0.1', done));
const through = `http://127.0.0.1:${liar.address().port}`;

const browser = await playwright[name].launch();
const problems = [];
let expected = [];
async function open(at = through, options = {}) {
  const context = await browser.newContext({ acceptDownloads: true, viewport: { width: 1280, height: 800 }, ...options });
  const page = await context.newPage();
  page.setDefaultTimeout(20000);
  page.on('console', line => { if (line.type() === 'error' && !/Failed to load resource|status of|Content-Length|favicon\.ico/.test(line.text())) problems.push(line.text()); });
  page.on('pageerror', error => problems.push(`page: ${error.message}`));
  page.on('dialog', box => { if (box.type() === 'alert') problems.push('an alert ran'); box.accept().catch(() => {}); });
  page.on('request', asked => { const url = new URL(asked.url()); if (!['blob:', 'data:'].includes(url.protocol) && url.origin !== at) problems.push(`asked for ${asked.url()}`); });
  // Saving through the browser's own window cannot be pressed in a test.
  await page.addInitScript(() => { delete window.showSaveFilePicker; });
  // So that there is a page to go back to.
  await page.goto(`${at}/`);
  await page.goto(`${at}/drive`);
  return page;
}
async function signIn(page, password = PASSWORD) {
  await page.fill('input[name=username]', 'anna');
  await page.fill('input[name=password]', password);
  await page.click('form button.main');
}
const row = (page, title) => page.locator('.row', { has: page.locator(`.name[title=${JSON.stringify(title)}]`) });
const names = page => page.locator('.row .name').evaluateAll(all => all.map(one => one.title));
const quiet = page => page.waitForFunction(() => ![...document.querySelectorAll('.transfers li')].some(one => !('over' in one.dataset)), null, { timeout: 60000 });
async function upload(page, files) {
  await page.setInputFiles('#app input[type=file]', files.map(([title, buffer, mimeType = 'application/octet-stream']) => ({ name: title, mimeType, buffer })));
  await page.waitForTimeout(200);
  await quiet(page);
}
async function choose(page, title, what) {
  await row(page, title).locator('.round').click();
  await page.locator('.menu button', { hasText: what }).click();
}
async function save(page, title) {
  const coming = page.waitForEvent('download', { timeout: 15000 }).catch(() => null);
  await choose(page, title, 'Save on this device');
  const download = await coming;
  if (!download) return null;
  const parts = [];
  for await (const part of await download.createReadStream()) parts.push(part);
  return Buffer.concat(parts);
}
const typed = async (page, text) => { await page.fill('dialog input', text); await page.click('dialog button.main'); await page.waitForSelector('dialog', { state: 'detached' }); };
const said = page => page.locator('#say').innerText();

// --- Somebody who has nothing but a browser
let page = await open();
const joining = await open();
await joining.goto('about:blank');
await joining.goto(`${through}/drive#join=${code}&name=anna`);
check('the code is out of the address at once', joining.url() === `${through}/drive`, joining.url());
check('the warning is on the page for joining', (await joining.innerText('.trust')).includes('could change this page and then read all your files'));
check('the name is filled in', await joining.inputValue('input[name=username]') === 'anna');
await joining.fill('input[name=new-password]', PASSWORD);
await joining.fill('input[name=again]', 'something else 123');
await joining.click('form button.main');
check('two different passwords are noticed', (await joining.innerText('.problem')).includes('not the same'));
await joining.fill('input[name=again]', PASSWORD);
await joining.click('form button.main');
await joining.waitForSelector('.key');
check('there is a recovery key', /^[A-Z0-9-]{60,}$/.test((await joining.innerText('.key')).trim()), await joining.innerText('.key'));
await joining.click('text=I wrote it down');
await joining.waitForSelector('.empty');
await joining.context().close();

// --- Signing in
check('the warning is on the sign-in page', (await page.innerText('.trust')).startsWith('Whoever controls 127.0.0.1 could change this page and then read all your files and shared folders.'));
await signIn(page, 'not the password');
await page.waitForSelector('.problem:visible');
check('a wrong password is told', (await page.innerText('.problem')).includes('is not right'));
await signIn(page);
await page.waitForSelector('.empty');

// --- Files
const sizes = [0, 1, 1048575, 1048576, 1048577, 7_300_000];
const files = sizes.map((size, at) => [`Übersicht ${at} 🚲.bin`, made(at + 1, size)]);
await upload(page, files);
await page.reload();
await page.waitForSelector('input[name=password]');
check('a reload signs out', await page.locator('.content').count() === 0);
await signIn(page);
await page.waitForSelector('.row');
for (const [title, bytes] of files) {
  const got = await save(page, title);
  check(`${title} comes back the same`, got && sha(got) === sha(bytes), got?.length);
}
const second = made(50, 1_500_000);
await upload(page, [[files[1][0], second]]);
check('the same name is a new version', (await names(page)).filter(one => one === files[1][0]).length === 1);
check('with the new contents', sha(await save(page, files[1][0]) ?? '') === sha(second));

const nasty = ['<img src=x onerror=alert(1)>.txt', '</script><script>alert(2)</script>.txt', '__proto__', 'invoice\u202Egpj.exe', "'\"`${alert(3)}.md"];
await upload(page, nasty.map(title => [title, Buffer.from('hello')]));
await row(page, nasty.at(-1)).waitFor();
const shown = await names(page);
check('names are only text', nasty.every(title => shown.includes(title.replaceAll('/', '_'))), JSON.stringify(shown));
const disguised = [['page.html', '<script>alert(4)</script>'], ['drawing.svg', '<svg xmlns="http://www.w3.org/2000/svg" onload="alert(5)"/>'], ['false.png', '<script>alert(6)</script>'], ['false.pdf', '%PDF-1.4 nothing']];
await upload(page, disguised.map(([title, text]) => [title, Buffer.from(text)]));
for (const [title] of disguised) {
  await row(page, title).locator('.name').click();
  await page.waitForSelector('.stage .wait p');
  check(`${title} does not run`, await page.locator('.stage iframe, .stage object, .stage embed, .stage svg script').count() === 0);
  await page.keyboard.press('Escape');
}
// Their names make them pictures, so they would stand between the photos below.
for (const title of ['false.png', 'drawing.svg']) {
  await choose(page, title, 'Move to trash');
  await page.waitForSelector(`.row .name[title="${title}"]`, { state: 'detached' });
}
await upload(page, [['long.txt', Buffer.alloc(3_000_000, 'line of text\n')]]);
await row(page, 'long.txt').locator('.name').click();
await page.waitForSelector('.stage pre');
check('of a long text there is the beginning', (await page.innerText('.stage pre')).includes('This is the beginning'));
await page.keyboard.press('Escape');

await page.click('button:has-text("New")');
await page.click('.menu >> text=New folder');
await typed(page, 'Plans');
await page.waitForSelector('.row .name[title="Plans"]');
await choose(page, 'long.txt', 'Rename');
await typed(page, 'short.txt');
await page.waitForSelector('.row .name[title="short.txt"]');
await choose(page, 'short.txt', 'Rename');
await typed(page, '__PROTO__');
await page.waitForSelector('#say span');
check('a name is not given twice', (await said(page)).includes('already'));
await choose(page, 'short.txt', 'Move to folder');
await page.click('.pick button:has-text("Plans")');
await page.click('dialog >> text=Move here');
await page.waitForSelector('.row .name[title="short.txt"]', { state: 'detached' });
await row(page, 'Plans').locator('.name').click();
await page.waitForSelector('.row .name[title="short.txt"]');
check('a file moves into a folder', (await names(page)).length === 1);
check('and its contents stay', (await save(page, 'short.txt'))?.length === 2_999_997 || (await save(page, 'short.txt'))?.length === 3_000_000);
await page.goBack();
await page.waitForSelector('.row .name[title="Plans"]');
await choose(page, 'Plans', 'Move to trash');
await page.waitForSelector('.row .name[title="Plans"]', { state: 'detached' });
await page.click('#say button:has-text("Undo")');
await page.waitForSelector('.row .name[title="Plans"]');
await row(page, 'Plans').locator('.name').click();
await page.waitForSelector('.row .name[title="short.txt"]');
check('undo brings the folder back with what was in it', true);
await page.click('.place >> text=My Drive');
await page.fill('.search input', 'übersicht 3');
await page.waitForFunction(() => document.querySelectorAll('.row').length === 1);
check('search finds it', (await names(page))[0] === files[3][0]);
await page.fill('.search input', '');

// --- Photos
const pictures = await page.evaluate(async () => {
  const draw = async (colour, kind) => {
    const canvas = document.createElement('canvas');
    canvas.width = 900; canvas.height = 600;
    const paint = canvas.getContext('2d');
    paint.fillStyle = colour; paint.fillRect(0, 0, 900, 600);
    const blob = await new Promise(done => canvas.toBlob(done, kind));
    return [...new Uint8Array(await blob.arrayBuffer())];
  };
  return Promise.all([draw('teal', 'image/jpeg'), draw('orange', 'image/png')]);
});
await page.click('.place >> text=Photos');
const pick = async list => {
  const chooser = page.waitForEvent('filechooser');
  await page.click('text=Add photos');
  await (await chooser).setFiles(list);
  await page.waitForTimeout(300);
  await quiet(page);
};
const photos = [{ name: 'IMG_20261224_180000.jpg', mimeType: 'image/jpeg', buffer: Buffer.from(pictures[0]) }, { name: 'IMG_20250704_120000.png', mimeType: 'image/png', buffer: Buffer.from(pictures[1]) }];
await pick(photos);
await page.waitForFunction(() => document.querySelectorAll('.photo img').length === 2);
check('photos are sorted by month', JSON.stringify(await page.locator('.month h2').allInnerTexts()) === JSON.stringify(['December 2026', 'July 2025']), await page.locator('.month h2').allInnerTexts());
await pick([{ ...photos[0], name: 'the same one.jpg' }]);
check('the same photo is not stored twice', (await page.innerText('.transfers')).includes('There already') && await page.locator('.photo').count() === 2);
await page.locator('.photo').first().click();
await page.waitForSelector('.stage > img');
check('a photo opens large', await page.locator('.stage > img').evaluate(one => one.naturalWidth) === 900);
await page.keyboard.press('ArrowRight');
await page.waitForFunction(() => document.querySelector('.viewer b').textContent.startsWith('IMG_2025'));
await page.keyboard.press('Escape');
await page.click('.place >> text=My Drive');

// --- Widths and the accessibility check
for (const width of [375, 768, 1280]) {
  await page.setViewportSize({ width, height: 800 });
  check(`nothing sticks out at ${width}`, await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
}

// --- A server that lies
const again = async () => { await page.context().close(); page = await open(); await signIn(page); await page.waitForSelector('.row, .problem:visible, .empty'); await page.waitForFunction(() => !document.querySelector('.progress')); };
const wanted = files[5][0], isBlob = ask => ask.method === 'GET' && ask.url.startsWith('/api/v1/blobs/');
const tell = () => page.locator('.transfers .problem').last().innerText({ timeout: 15000 });
let seen = 0;
const lies = {
  'a piece with one wrong bit': { after: (ask, bytes) => { if (isBlob(ask) && ++seen === 3) bytes[500] ^= 1; } },
  'two pieces that changed places': (() => { let first; return { after: (ask, bytes) => { if (!isBlob(ask)) return; const before = first; first = bytes; return before; } }; })(),
  'a piece that is cut off': { after: (ask, bytes) => isBlob(ask) && ++seen === 2 ? bytes.subarray(0, 900) : undefined },
  'a file without its last piece': { after: (ask, bytes) => { if (!/nodes\/[0-9a-f-]{36}$/.test(ask.url) || ask.method !== 'GET') return; const node = JSON.parse(bytes); node.chunks.pop(); return Buffer.from(JSON.stringify(node)); } },
  'a file with a piece too many': { after: (ask, bytes) => { if (!/nodes\/[0-9a-f-]{36}$/.test(ask.url) || ask.method !== 'GET') return; const node = JSON.parse(bytes); node.chunks.push({ ...node.chunks[0], chunk_index: node.chunks.length }); return Buffer.from(JSON.stringify(node)); } },
};
for (const [what, one] of Object.entries(lies)) {
  await again();
  seen = 0;
  lie = one;
  const got = await save(page, wanted);
  check(`${what}: nothing is saved`, got === null, got?.length);
  check(`${what}: it says so`, (await tell()).length > 10);
  lie = null;
}

// What is replaced stays on the server for a while, with everything that proves it to be the owner's.
await again();
let old;
lie = { after: (ask, bytes) => { if (ask.method === 'GET' && /nodes\/[0-9a-f-]{36}$/.test(ask.url)) old ??= bytes; } };
await save(page, files[1][0]);
await upload(page, [[files[1][0], made(60, 300)]]);
lie = { after: ask => ask.method === 'GET' && old && ask.url.endsWith(JSON.parse(old).id) ? old : undefined };
await choose(page, files[1][0], 'Save on this device');
await page.waitForSelector('input[name=password]');
check('an earlier version in place of the file is told, and ends it', (await page.innerText('form')).includes('older copy'));
lie = null;
await again();
let other;
lie = { after: (ask, bytes) => { if (ask.method !== 'GET' || !/nodes\/[0-9a-f-]{36}$/.test(ask.url)) return; const mine = other; other ??= bytes; return mine; } };
await save(page, files[2][0]);
await choose(page, files[3][0], 'Rename');
await typed(page, 'renamed.bin');
await page.waitForSelector('#say span');
check('another file is not renamed in its place', (await said(page)).includes('something else'), await said(page));
lie = null;

const list = bytes => {
  const long = bytes.readUInt16BE(28), head = bytes.subarray(0, 30 + long), items = [];
  for (let at = 30 + long; at < bytes.length;) { const size = bytes.readUInt32BE(at + 65); items.push(bytes.subarray(at, at + 69 + size)); at += 69 + size; }
  return { head, items };
};
const changeList = how => ({ after: (ask, bytes) => { if (!ask.url.startsWith('/api/v1/nodes/list')) return; const read = list(bytes); return how(read, bytes) ?? Buffer.concat([read.head, ...read.items]); } });
lie = changeList(({ items }) => {
  // The details of one file under the id of another.
  const [a, b] = [0, 1].map(at => items.findLastIndex((item, where) => item[32] === 0 && where !== (at ? items.findLastIndex(one => one[32] === 0) : -1)));
  const put = (at, details) => { items[at] = Buffer.concat([items[at].subarray(0, 65), details]); };
  const [one, other] = [items[a].subarray(65), items[b].subarray(65)];
  put(a, other); put(b, one);
});
await again();
check('swapped details are unreadable', (await names(page)).filter(one => one.startsWith('[UNREADABLE]')).length === 2, await names(page));
lie = changeList(({ items }) => { for (const item of items) item.fill(7, 16, 32); });
await again();
check('another folder is noticed', (await names(page)).every(one => one.startsWith('[UNREADABLE]')), await names(page));
lie = changeList((_, bytes) => bytes.subarray(0, bytes.length - 20));
await again();
check('a list that breaks off is told', (await said(page)).includes('breaks off'), await said(page));
let parts = 0;
lie = { after: (ask, bytes) => { if (!ask.url.startsWith('/api/v1/nodes/list')) return; parts++; const { items } = list(bytes), next = Buffer.from('0.5.00000000-0000-4000-8000-000000000000'), head = Buffer.alloc(30); bytes.copy(head, 0, 0, 28); head.writeUInt16BE(next.length, 28); return Buffer.concat([head, next, ...items]); } };
await page.context().close(); page = await open(); await signIn(page);
await page.waitForSelector('#say span');
check('a list that never ends stops', parts < 20, parts);
lie = null;

await again();
lie = { after: (ask, bytes) => { if (!ask.url.startsWith('/api/v1/sync/changes')) return; return Buffer.from(JSON.stringify({ ...JSON.parse(bytes), latest_seq: 1, events: [] })); } };
await page.click('button:has-text("New")');
await page.click('.menu >> text=New folder');
await typed(page, 'Later');
await page.waitForSelector('input[name=password]');
check('an older copy of the drive is told, and ends it', (await page.innerText('form')).includes('older copy'));

const signingIn = async (what, one, expect) => {
  lie = one;
  await page.context().close(); page = await open(); await signIn(page);
  await page.waitForSelector('.problem:visible');
  check(what, expect.test(await page.innerText('.problem')) && await page.locator('.content').count() === 0, await page.innerText('.problem'));
  lie = null;
};
const changeLogin = how => ({ after: (ask, bytes, status) => { if (ask.url !== '/api/v1/auth/login' || status !== 200) return; const answer = JSON.parse(bytes); how(answer.keystore); return Buffer.from(JSON.stringify(answer)); } });
const flip = text => { const bytes = Buffer.from(text, 'base64'); bytes[bytes.length - 1] ^= 1; return bytes.toString('base64'); };
await signingIn('another salt is refused', changeLogin(keys => { keys.salt_b64 = flip(keys.salt_b64); }), /do not belong/);
await signingIn('another public key is refused', changeLogin(keys => { keys.pq_public_key_b64 = flip(keys.pq_public_key_b64); }), /./);
await signingIn('a vault without new keys is refused', changeLogin(keys => { keys.cipher_suite = 'AES'; delete keys.pq_public_key_b64; delete keys.wrapped_pq_secret_key_b64; }), /app once/);
await signingIn('a message of the server is only text', { before: ask => ask.url === '/api/v1/auth/login' && { status: 400, body: JSON.stringify({ error: '<img src=x onerror=alert(7)>' }) } }, /<img src=x/);

// --- Trouble in the middle of an upload
await again();
let broken = 0;
lie = { before: ask => ask.method === 'PUT' && ask.url.includes('/blobs/') && ++broken <= 2 && { status: 503, body: '{"error":"busy"}' } };
const big = made(77, 4_400_000);
await upload(page, [['in between.bin', big]]);
lie = null;
check('a busy server is asked again', broken > 2 && sha(await save(page, 'in between.bin') ?? '') === sha(big));
lie = { before: ask => ask.method === 'PUT' && ask.url.includes('/blobs/') && { status: 401, body: '{"error":"unauthorized"}' } };
await page.setInputFiles('#app input[type=file]', [{ name: 'half.bin', mimeType: 'application/octet-stream', buffer: big }]);
await page.waitForSelector('input[name=password]');
lie = null;
check('an ended session signs out', (await page.innerText('form')).includes('signed out'));
await again();
check('and leaves no half file', !(await names(page)).includes('half.bin'));

// --- Signing out
await page.click('text=Sign out');
await page.waitForSelector('input[name=password]');
const left = () => page.evaluate(async () => ({
  local: localStorage.length, session: sessionStorage.length, cookies: document.cookie, text: document.body.innerText.includes('bersicht'),
  bases: (await indexedDB.databases?.() ?? []).length, caches: (await globalThis.caches?.keys() ?? []).length, workers: (await navigator.serviceWorker?.getRegistrations() ?? []).length,
}));
const nothing = JSON.stringify({ local: 0, session: 0, cookies: '', text: false, bases: 0, caches: 0, workers: 0 });
check('nothing is left behind', JSON.stringify(await left()) === nothing, JSON.stringify(await left()));
await page.goBack();
await page.goForward();
await page.waitForSelector('input[name=password]');
check('nor behind the back button', JSON.stringify(await left()) === nothing);

check('no script ran, nothing was asked for elsewhere, no error', problems.length === 0, JSON.stringify(problems));
await browser.close();
liar.close();
console.log(`${name}: ${passed} passed, ${failed} failed`);
process.exit(failed ? 1 : 0);
