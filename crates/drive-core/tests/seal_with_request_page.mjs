// Seals upload details with the file request page's own code, and checks link fingerprints with it.
// usage: node seal_with_request_page.mjs '{"public_key_b64", "request_id", "upload_id", "payload", "fingerprints"}'
import { readFile } from "node:fs/promises";

const input = JSON.parse(process.argv[2]);
const asset = name =>
  readFile(new URL("../../drive-server/static/" + name, import.meta.url), "utf8");
const library = await asset("request-crypto.js");
const page = (await asset("request.html")).replace("__REQUEST_ID__", input.request_id);
const scripts = [...page.matchAll(/<script[^>]*>([\s\S]*?)<\/script>/g)].map(match => match[1]);
const code = scripts.at(-1).replace(/main\(\);\s*$/, `
  const publicKey = base64ToBytes(input.public_key_b64);
  vaultKeys = await importVaultKey(publicKey);
  const sealed = await sealMetadata(input.payload, input.upload_id);
  return {
    envelope_b64: bytesToBase64(sealed),
    accepts: input.fingerprints.map(value => fingerprintMatches(value, publicKey))
  };`);
const run = new Function("input", `${library}\nreturn (async () => {${code}})()`);
console.log(JSON.stringify(await run(input)));
