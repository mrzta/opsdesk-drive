// Runs a file request page the way a browser would, optionally sending one local file.
// usage: node run_request_page.mjs <link> [<file> <name> <mime>]
import { readFile } from "node:fs/promises";

const [linkUrl, filePath, fileName, mimeType] = process.argv.slice(2);
const link = new URL(linkUrl);
const page = await (await fetch(link)).text();
const script = [...page.matchAll(/<script[^>]*>([\s\S]*?)<\/script>/g)].map(match => match[1]).join("\n");

const elements = {};
globalThis.document = {
  title: "",
  getElementById(id) {
    return (elements[id] ??= {
      hidden: false,
      disabled: false,
      textContent: "",
      files: [],
      addEventListener() {}
    });
  }
};
globalThis.location = link;
const realFetch = globalThis.fetch;
globalThis.fetch = (path, options) => realFetch(new URL(path, link), options);

if (filePath) {
  const bytes = await readFile(filePath);
  globalThis.__testFiles = [
    new File([bytes], fileName || "upload.bin", {
      type: mimeType || "application/octet-stream"
    })
  ];
}

const tail = filePath
  ? "await main(); await uploadFiles(globalThis.__testFiles);"
  : "await main();";
const run = script.replace(/main\(\);\s*$/, tail);

let failure = null;
try {
  await new Function("return (async () => {" + run + "})()")();
} catch (error) {
  failure = error instanceof Error ? error.message : String(error);
}
console.log(JSON.stringify({
  title: elements.title?.textContent ?? "",
  status: elements.status?.textContent ?? "",
  error: elements.error?.textContent ?? "",
  fingerprint: elements.fingerprint?.textContent ?? "",
  failure
}));
