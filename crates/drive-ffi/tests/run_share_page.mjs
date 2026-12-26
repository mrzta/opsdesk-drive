// Runs the script of a share page the way a browser would and prints what it offers to download.
// usage: node run_share_page.mjs <link>
const link = new URL(process.argv[2]);
const page = await (await fetch(link)).text();
const script = page.match(/<script[^>]*>([\s\S]*)<\/script>/)[1];

const elements = {};
globalThis.document = { getElementById: (id) => (elements[id] ??= { hidden: true }) };
globalThis.location = link;
const realFetch = globalThis.fetch;
globalThis.fetch = (path, options) => realFetch(new URL(path, link), options);
let offered;
URL.createObjectURL = (blob) => ((offered = blob), "blob:offered");

await new Function("return (async () => {" + script.replace(/main\(\);\s*$/, "await main();") + "})()")();
const contents = offered ? Buffer.from(await offered.arrayBuffer()).toString("hex") : null;
console.log(JSON.stringify({ title: elements.title.textContent, name: elements.download?.download, contents }));
