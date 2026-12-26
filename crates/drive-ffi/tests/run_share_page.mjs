// Runs the script of a share page the way a browser would and prints what it offers to download.
// usage: node run_share_page.mjs <link> [password] [file to choose in a shared folder]
// Flags: --download-all, --toggle-theme, --fail-blobs <n> (simulate a lost connection).
const rawArgs = process.argv.slice(2);
const link = new URL(rawArgs[0]);
const options = { downloadAll: false, toggleTheme: false, failBlobs: 0 };
const positional = [];
for (let i = 1; i < rawArgs.length; i++) {
  const arg = rawArgs[i];
  if (arg === "--download-all" || arg === "--all") options.downloadAll = true;
  else if (arg === "--toggle-theme") options.toggleTheme = true;
  else if (arg === "--fail-blobs") options.failBlobs = Number(rawArgs[++i] ?? 1) || 1;
  else if (arg.startsWith("--fail-blobs=")) {
    options.failBlobs = Number(arg.slice("--fail-blobs=".length)) || 1;
  } else positional.push(arg);
}
let [password, choice] = positional;
if (choice === "--all") {
  options.downloadAll = true;
  choice = undefined;
}

const pageResponse = await fetch(link);
const page = await pageResponse.text();
const script = page.match(/<script[^>]*>([\s\S]*)<\/script>/)[1];

const element = (tag = "div") => ({
  tagName: String(tag).toUpperCase(),
  hidden: true,
  children: [],
  listeners: {},
  dataset: {},
  attributes: {},
  style: {},
  textContent: "",
  disabled: false,
  value: "",
  addEventListener(name, run) {
    const previous = this.listeners[name];
    if (!previous) this.listeners[name] = run;
    else if (Array.isArray(previous)) previous.push(run);
    else this.listeners[name] = [previous, run];
  },
  append(...items) { this.children.push(...items); },
  appendChild(item) { this.children.push(item); return item; },
  replaceChildren(...items) { this.children = items; },
  setAttribute(name, value) {
    this.attributes[name] = String(value);
    if (name === "hidden") this.hidden = true;
    if (name.startsWith("data-")) {
      const key = name.slice(5).replace(/-([a-z])/g, (_, letter) => letter.toUpperCase());
      this.dataset[key] = String(value);
    }
  },
  getAttribute(name) { return this.attributes[name] ?? null; },
  removeAttribute(name) {
    delete this.attributes[name];
    if (name === "hidden") this.hidden = false;
    if (name.startsWith("data-")) {
      const key = name.slice(5).replace(/-([a-z])/g, (_, letter) => letter.toUpperCase());
      delete this.dataset[key];
    }
  },
  remove() {},
  focus() { globalThis.document.activeElement = this; },
  click() {},
});
const elements = {};
globalThis.document = {
  activeElement: null,
  documentElement: element("html"),
  getElementById: (id) => (elements[id] ??= element("div")),
  createElement: (tag) => element(tag),
  addEventListener() {},
};
globalThis.requestAnimationFrame ??= (run) => setTimeout(run, 0);
globalThis.location = link;
const realFetch = globalThis.fetch;
const requests = [];
let failBlobsLeft = options.failBlobs;
globalThis.fetch = (path, requestOptions) => {
  const target = new URL(path, link);
  requests.push(target.pathname + target.search);
  if (failBlobsLeft > 0 && /\/blobs\//.test(target.pathname)) {
    failBlobsLeft -= 1;
    return Promise.reject(new TypeError("simulated lost connection"));
  }
  return realFetch(target, requestOptions);
};
let offered;
URL.createObjectURL = (blob) => ((offered = blob), "blob:offered");
URL.revokeObjectURL = () => {};

await new Function("return (async () => {" + script.replace(/main\(\);\s*$/, "await main();") + "})()")();

const listenersOf = (item, type) => {
  const listener = item?.listeners?.[type];
  if (!listener) return [];
  return Array.isArray(listener) ? listener : [listener];
};
const trigger = async (item, type = "click", event = { preventDefault() {} }) => {
  if (!item) return;
  const listeners = listenersOf(item, type);
  if (listeners.length) {
    for (const run of listeners) await run(event);
  } else if (type === "click" && typeof item.click === "function") {
    item.click();
  }
};

if (password) {
  elements.password ??= element("input");
  elements.password.value = password;
  await trigger(elements["password-form"], "submit", { preventDefault() {} });
}
if (options.toggleTheme) await trigger(elements["theme-toggle"]);

const buttons = (item) => [
  ...(item?.listeners?.click ? [item] : []),
  ...(item?.children ?? []).flatMap(buttons),
];
let files = buttons(elements.files);
let chosen = null;
if (choice) {
  for (let page = 0; page < 1000; page++) {
    files = buttons(elements.files);
    chosen = files.find((item) => String(item.textContent || "").startsWith(choice));
    if (chosen || !elements.next || elements.next.hidden) break;
    await trigger(elements.next);
  }
}
if (options.downloadAll) {
  await trigger(elements["download-all"]);
} else if (chosen) {
  await trigger(chosen);
}
const contents = offered ? Buffer.from(await offered.arrayBuffer()).toString("hex") : null;

function summarizePreview(preview) {
  if (!preview || preview.hidden) return null;
  const child = preview.children?.[0];
  if (!child) return null;
  const summary = {
    kind: preview.dataset.kind || null,
    tag: String(child.tagName || "").toLowerCase(),
    text: typeof child.textContent === "string" ? child.textContent : null,
  };
  if (child.src) summary.src = child.src;
  if (child.alt) summary.alt = child.alt;
  if ("controls" in child) summary.controls = !!child.controls;
  if (child.type) summary.type = child.type;
  return summary;
}

console.log(JSON.stringify({
  title: elements.title?.textContent,
  status: elements.status?.textContent,
  files: files.map((file) => file.textContent),
  name: elements.download?.download,
  contents,
  preview: summarizePreview(elements.preview),
  theme: document.documentElement.dataset.theme ?? null,
  csp: pageResponse.headers.get("content-security-policy"),
  downloadAllAvailable: !!(elements["download-all"] && !elements["download-all"].hidden),
  requests,
}));
