// Runs the script of a share page the way a browser would and prints what it offers to download.
// usage: node run_share_page.mjs <link> [password] [file to choose in a shared folder]
const link = new URL(process.argv[2]);
const page = await (await fetch(link)).text();
const script = page.match(/<script[^>]*>([\s\S]*)<\/script>/)[1];

const element = () => ({
  hidden: true,
  children: [],
  listeners: {},
  dataset: {},
  addEventListener(name, run) { this.listeners[name] = run; },
  append(...items) { this.children.push(...items); },
  appendChild(item) { this.children.push(item); return item; },
  replaceChildren(...items) { this.children = items; },
  setAttribute() {},
  focus() {},
  click() {},
});
const elements = {};
globalThis.document = {
  getElementById: (id) => (elements[id] ??= element()),
  createElement: element,
};
globalThis.requestAnimationFrame ??= (run) => setTimeout(run, 0);
globalThis.location = link;
const realFetch = globalThis.fetch;
globalThis.fetch = (path, options) => realFetch(new URL(path, link), options);
let offered;
URL.createObjectURL = (blob) => ((offered = blob), "blob:offered");

await new Function("return (async () => {" + script.replace(/main\(\);\s*$/, "await main();") + "})()")();
const [password, choice] = process.argv.slice(3);
if (password) {
  elements.password.value = password;
  await elements["password-form"].listeners.submit({ preventDefault() {} });
}
const buttons = (item) => [...(item?.listeners?.click ? [item] : []), ...(item?.children ?? []).flatMap(buttons)];
const files = buttons(elements.files);
if (choice) await files.find((file) => file.textContent.startsWith(choice)).listeners.click();
const contents = offered ? Buffer.from(await offered.arrayBuffer()).toString("hex") : null;
console.log(JSON.stringify({ title: elements.title.textContent, status: elements.status.textContent, files: files.map((file) => file.textContent), name: elements.download?.download, contents }));
