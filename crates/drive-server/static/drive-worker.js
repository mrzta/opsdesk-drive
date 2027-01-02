// Runs apart from the page and holds the keys, which never leave it. drive-core.js comes before this.
'use strict';
let password, vault, made;
const open = new Map();
let handles = 0;
const keep = thing => (open.set(++handles, thing), handles);
const slices = new FileReaderSync();
const work = {
  start: bytes => wasm_bindgen({ module_or_path: bytes }).then(() => undefined),
  account: name => wasm_bindgen.account_id(name),
  password(name, typed, salt) {
    password?.free();
    password = new wasm_bindgen.Password(name, typed, salt);
    return password.proof();
  },
  unlock(keystore) {
    const opened = password.open(keystore);
    vault?.free();
    vault = opened;
  },
  forgetPassword() {
    password?.free();
    password = undefined;
  },
  newAccount(name, typed, code) {
    made?.free();
    made = new wasm_bindgen.NewAccount(name, typed, code);
    return { body: made.body(), key: made.recovery_key() };
  },
  openNew(keystore) {
    vault = made.open(keystore);
    made.free();
    made = undefined;
  },
  list: part => JSON.parse(vault.read_list(new Uint8Array(part))),
  item: node => JSON.parse(vault.read_item(node)),
  trashItem: node => JSON.parse(vault.read_trash(node)),
  previews(bytes) {
    // For each picture: the id, the length, and what is sealed.
    const view = new DataView(bytes), found = [];
    for (let at = 0; at + 20 <= bytes.byteLength;) {
      const hex = Array.from(new Uint8Array(bytes, at, 16), byte => byte.toString(16).padStart(2, '0')).join('');
      const id = hex.replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/, '$1-$2-$3-$4-$5');
      const long = view.getUint32(at + 16);
      if (at + 20 + long > bytes.byteLength || long > 70000) break;
      try {
        found.push([id, vault.open_preview(id, new Uint8Array(bytes, at + 20, long)).buffer]);
      } catch {
        // One that is damaged, or from before the photo changed, is as good as none.
      }
      at += 20 + long;
    }
    return found;
  },
  sealPreview: (id, picture) => vault.seal_preview(id, new Uint8Array(picture)).buffer,
  read(node, id) {
    const file = vault.open_file(node, id);
    return { file: keep(file), pieces: file.pieces(), name: file.name(), kind: file.kind(), size: file.size() };
  },
  piece(file, sealed) {
    // So much is never in one, and it would only fill the memory.
    if (sealed.byteLength > 1048576 + 64) throw new Error('A piece of the file has the wrong size.');
    return open.get(file).open(new Uint8Array(sealed)).buffer;
  },
  isWhole: file => open.get(file).is_whole(),
  write(name, parent, id, current, date) {
    const file = vault.new_file(name, parent, id, current, date);
    return { file: keep(file), id: file.id() };
  },
  digest(blob) {
    const digest = new wasm_bindgen.Digest();
    for (let at = 0; at < blob.size; at += 4194304) digest.add(new Uint8Array(slices.readAsArrayBuffer(blob.slice(at, at + 4194304))));
    const done = digest.finish();
    digest.free();
    return done;
  },
  photoId: (digest, session) => vault.photo_id(digest, session),
  lookAtPhoto: (node, digest, session) => vault.look_at_photo(node, digest, session),
  writePhoto(name, parent, digest, session, date) {
    const file = vault.new_photo(name, parent, digest, session, date);
    return { file: keep(file), id: file.id() };
  },
  seal(file, blob) {
    const sealed = open.get(file).seal(new Uint8Array(slices.readAsArrayBuffer(blob)));
    return { sealed: sealed.buffer, place: open.get(file).place() };
  },
  commit(file) {
    const done = vault.commit_file(open.get(file));
    open.delete(file);
    return done;
  },
  close(file) {
    open.get(file)?.free();
    open.delete(file);
  },
  folder: (name, parent, now) => vault.new_folder(name, parent, now),
  rename: (node, id, name, parent, now) => vault.rename(node, id, name, parent, now),
  deviceName: (session, name) => vault.device_name(session, name),
  photoDate: (blob, name, changed) => wasm_bindgen.photo_date(new Uint8Array(slices.readAsArrayBuffer(blob)), name, changed),
};
onmessage = async ({ data: [number, what, ...given] }) => {
  try {
    const done = await work[what](...given);
    const move = [];
    for (const thing of [done, done?.sealed, ...(Array.isArray(done) ? done.map(one => one?.[1]) : [])]) {
      if (thing instanceof ArrayBuffer) move.push(thing);
    }
    postMessage([number, true, done], move);
  } catch (error) {
    postMessage([number, false, String(error?.message ?? error)]);
  }
};
