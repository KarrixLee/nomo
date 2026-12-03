// TR: `pair` command — start (default) / `--show-code` (checklist TR-120…TR-127), with the six-word
// code (TR-112…TR-115) and the QR + local pairing page (TR-116…TR-119).
import { expect } from "bun:test";
import { pbkdf2Sync } from "node:crypto";
import { chmodSync } from "node:fs";
import { crypto, spec, TEST_PAIRING } from "../../harness";

const EXPIRES = "This expires in 10 minutes. Keep this session open — the next step waits for your phone.";
const HIDDEN_CODE = 'The one-time code is hidden for privacy — click "Tap to reveal code" on the pairing page. If you can\'t open a browser, re-run with --show-code to read it in the terminal instead.';
const NO_BROWSER = 'No browser page was opened (--show-code). Enter the code in the Nomo app: Sessions → "Pair a Computer" → "Enter code".';

/** A URL nothing listens on (a port that was just free), for "the worker cannot be reached". */
function closedUrl(): string {
  const s = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response() });
  const url = `http://127.0.0.1:${s.port}`;
  s.stop(true);
  return url;
}

const lines = (stdout: string) => stdout.split("\n").filter(Boolean);

spec("BS-TR-47", "a refused or unreachable /pair/start prints one exact line, exits 1, and never writes or revokes a config", { paired: false }, async (sb) => {
  const unreachable = closedUrl();
  let r = await sb.run("pair", { env: { NOMO_WORKER_URL: `${unreachable}/` } });
  expect(r.exitCode).toBe(1);
  expect(r.stdout).toBe(`Could not reach the worker at ${unreachable} — check your network and try again.\n`);
  expect(sb.file("config.json").exists).toBe(false);

  sb.write("config.json", sb.pairing);
  const healthy = sb.file("config.json").text;
  for (const [status, line] of [
    [429, "Too many pairing attempts from this network — wait an hour and try again."],
    [409, "Pairing id collision with an existing pairing — just run pair again."],
    [500, "The worker rejected the pairing request (HTTP 500) — try again."],
  ] as const) {
    sb.relay.on("POST /v1/cc/pair/start", { status, json: { error: "no" } });
    r = await sb.run("pair");
    expect(r.exitCode).toBe(1);
    expect(r.stdout).toBe(`${line}\n`);
    expect(sb.file("config.json").text).toBe(healthy);
  }
  expect(sb.relay.find("POST /v1/cc/pair/revoke")).toEqual([]);
  expect(sb.relay.find("POST /v1/cc/pair/start")).toHaveLength(3);
});

spec("BS-TR-48", "pair registers a fresh pairing, writes the pending config and a 0600 page, starts the helper, and prints no secret", { paired: false, helper: true, env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence" } }, async (sb) => {
  sb.write("pair.html", "stale page");
  const t0 = Date.now();
  const r = await sb.run("pair");

  expect(r.exitCode).toBe(0);
  const page = sb.file("pair.html");
  expect(lines(r.stdout)).toEqual([`Open this file in a browser: ${page.path}`, EXPIRES]);
  expect(r.stdout).not.toContain("nomo://pair");
  expect(r.stdout).not.toContain("█");

  const config = sb.file("config.json");
  expect(config.mode).toBe("0600");
  const c = config.json();
  expect(Object.keys(c)).toEqual(["url", "pairingId", "pcSecret", "qrSecretB64", "pcEphPrivB64", "pcKemDkB64", "createdAt"]);
  expect(c.url).toBe(sb.relay.url);
  expect(c.pairingId).toMatch(/^[0-9a-f]{32}$/);
  expect(c.pcSecret).toMatch(/^[A-Za-z0-9_-]{32}$/);
  expect(crypto.fromB64url(c.qrSecretB64)).toHaveLength(16);
  expect(c.qrSecretB64).toMatch(/^[A-Za-z0-9_-]{22}$/);
  expect(c.pcEphPrivB64).toMatch(/^[A-Za-z0-9_-]+$/);
  // The ML-KEM-768 decapsulation key of the hybrid ratchet (NOM-243): 2400 bytes, 0600 with the rest.
  expect(c.pcKemDkB64).toMatch(/^[A-Za-z0-9_-]{3200}$/);
  expect(c.createdAt).toBeGreaterThanOrEqual(t0);

  const [start, ...more] = sb.relay.find("POST /v1/cc/pair/start");
  expect(more).toEqual([]);
  expect(Object.keys(start!.json)).toEqual(["pairingId", "pcAuthHash", "pcEphPub", "pcKemEk"]);
  expect(start!.json.pairingId).toBe(c.pairingId);
  expect(start!.json.pcAuthHash).toBe(await crypto.sha256Hex(c.pcSecret));
  expect(start!.json.pcEphPub).toMatch(/^[A-Za-z0-9_-]{87}$/);
  const pub = crypto.fromB64url(start!.json.pcEphPub);
  expect(pub).toHaveLength(65);
  expect(pub[0]).toBe(0x04);
  // Its encapsulation key, 1184 bytes, is the one inside the stored decapsulation key (FIPS 203 dk layout).
  expect(start!.json.pcKemEk).toMatch(/^[A-Za-z0-9_-]{1579}$/);
  expect(crypto.toHex(crypto.fromB64url(c.pcKemDkB64).slice(1152, 2336))).toBe(crypto.toHex(crypto.fromB64url(start!.json.pcKemEk)));

  expect(page.mode).toBe("0600");
  expect(page.text).toContain("<title>Pair with Nomo</title>");
  expect(page.text).toContain("<svg");
  expect(page.text).not.toContain("stale page");
  expect(page.text).not.toContain('id="code"'); // QR-only: no code section

  // After the pending config, pair starts the helper, so the pairing completes even without `pair wait`.
  const holder = await sb.waitFor(() => Number(sb.file("watchdog.pid").text.split(" ")[0]) || null, { what: "a helper holding watchdog.pid" });
  expect(sb.helperProcesses().map((p) => p.pid)).toContain(holder);
});

spec("BS-TR-49", "with a channel the page carries the hidden six-word code and a QR of the deep link; --show-code prints the code instead", { paired: false }, async (sb) => {
  sb.relay.channel = 7;
  let r = await sb.run("pair");
  expect(r.exitCode).toBe(0);
  const page = sb.file("pair.html");
  expect(lines(r.stdout)).toEqual([`Open this file in a browser: ${page.path}`, EXPIRES, HIDDEN_CODE]);
  let c = sb.file("config.json").json();
  expect(Object.keys(c)).toEqual(["url", "pairingId", "pcSecret", "qrSecretB64", "pcEphPrivB64", "pcKemDkB64", "codeIkmB64", "createdAt"]);

  // The code: "<channel>-w1-…-w6", blurred until revealed, and codeIkm = PBKDF2 of the six words.
  const code = /<span class="code code-hidden" id="code"[^>]*>([^<]*)<\/span>/.exec(page.text)?.[1];
  expect(code).toMatch(/^7(-[a-z]{3,8}){6}$/);
  expect(page.text).toContain(">Tap to reveal code</button>");
  expect(c.codeIkmB64).toBe(codeIkm(code!.slice(2), c.pairingId));
  expect(page.text).toContain(`connect-src ${sb.relay.url}">`);
  expect(page.text).toContain(JSON.stringify(c.pcSecret));
  expect(r.stdout).not.toContain(code!.slice(2));

  // The QR in the page encodes the deep link: worker url (u, not the default one), id, QR secret, key.
  const start = sb.relay.find("POST /v1/cc/pair/start").at(-1)!.json;
  expect(decodeQR(page.text)).toBe(
    `nomo://pair?v=1&u=${crypto.b64url(new TextEncoder().encode(sb.relay.url))}&p=${c.pairingId}&s=${c.qrSecretB64}&e=${start.pcEphPub}`,
  );

  // --show-code: the code on the terminal, no page.
  r = await sb.run("pair", { args: ["--show-code"] });
  expect(r.exitCode).toBe(0);
  expect(sb.file("pair.html").exists).toBe(false);
  c = sb.file("config.json").json();
  const [first, second, ...rest] = lines(r.stdout).filter((l) => !l.startsWith("Revoking the previous pairing"));
  expect(rest).toEqual([]);
  expect(first).toMatch(/^One-time code: 7(-[a-z]{3,8}){6} · expires in 10 min$/);
  expect(c.codeIkmB64).toBe(codeIkm(first!.slice("One-time code: 7-".length, first!.indexOf(" ·")), c.pairingId));
  expect(second).toBe(NO_BROWSER);

  // No channel: --show-code falls back to the page.
  sb.relay.channel = undefined;
  r = await sb.run("pair", { args: ["--show-code"] });
  expect(lines(r.stdout).filter((l) => !l.startsWith("Revoking"))).toEqual([`Open this file in a browser: ${page.path}`, EXPIRES]);
  expect(sb.file("pair.html").exists).toBe(true);
});

spec("BS-TR-51", "re-pairing revokes the previous pairing only after /pair/start succeeds, clears free-mode, and a failed revoke does not block", async (sb) => {
  sb.write("free-mode", String(Date.now()));
  let r = await sb.run("pair");
  expect(r.exitCode).toBe(0);
  expect(lines(r.stdout)[0]).toBe(`Revoking the previous pairing (pairing ${TEST_PAIRING.pairingId.slice(0, 8)}…) before starting fresh.`);
  const start = sb.relay.find("POST /v1/cc/pair/start")[0]!;
  const [revoke, ...more] = sb.relay.find("POST /v1/cc/pair/revoke");
  expect(more).toEqual([]);
  expect(revoke!.n).toBeGreaterThan(start.n);
  expect(revoke!.headers).toMatchObject({ "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret });
  expect(sb.file("free-mode").exists).toBe(false);
  expect(sb.file("config.json").json()).toHaveProperty("qrSecretB64");

  // A pending pairing is revoked too — at ITS url; one that cannot be reached is skipped silently.
  const pending = { ...sb.file("config.json").json(), url: closedUrl() };
  sb.write("config.json", pending);
  r = await sb.run("pair");
  expect(r.exitCode).toBe(0);
  expect(lines(r.stdout)[0]).toBe(`Revoking the previous pairing (pairing ${pending.pairingId.slice(0, 8)}…) before starting fresh.`);
  expect(sb.relay.find("POST /v1/cc/pair/revoke")).toHaveLength(1);
  expect(sb.file("config.json").json().pairingId).not.toBe(pending.pairingId);
});

spec("BS-TR-2651", "a re-pair whose pending config cannot be written revokes nothing: the healthy pairing stays as it was", async (sb) => {
  const healthy = sb.file("config.json").text;
  chmodSync(sb.path(""), 0o500); // the state folder takes no new file: the pending config's write fails
  let r;
  try {
    r = await sb.run("pair");
  } finally {
    chmodSync(sb.path(""), 0o700);
  }
  expect(r.exitCode).toBe(1);
  expect(r.stderr).toBe("nomo pair: could not write config.json\n");
  expect(sb.relay.find("POST /v1/cc/pair/start")).toHaveLength(1);
  expect(sb.relay.find("POST /v1/cc/pair/revoke")).toEqual([]);
  expect(sb.file("config.json").text).toBe(healthy);
});

/** codeIkm = PBKDF2-HMAC-SHA256("w1-…-w6", "nomo-pair-code-v2|" + pairingId, 600 000, 32), b64url. */
function codeIkm(words: string, pairingId: string): string {
  return crypto.b64url(pbkdf2Sync(words, `nomo-pair-code-v2|${pairingId}`, 600_000, 32, "sha256"));
}

// ── A minimal QR reader for the page's SVG: byte mode, versions 1–10, levels L/Q, no damage ──────────
// (ISO 18004; the layout and tables follow Nayuki's reference encoder, which the engine matches.)
const ECC = { L: [7, 10, 15, 20, 26, 18, 20, 24, 30, 18], Q: [13, 22, 18, 26, 18, 24, 18, 22, 20, 24] };
const BLOCKS = { L: [1, 1, 1, 1, 1, 2, 2, 2, 2, 4], Q: [1, 1, 2, 2, 4, 4, 6, 6, 8, 8] };
const MASKS: ((x: number, y: number) => boolean)[] = [
  (x, y) => (x + y) % 2 === 0, (_, y) => y % 2 === 0, (x) => x % 3 === 0, (x, y) => (x + y) % 3 === 0,
  (x, y) => (Math.floor(x / 3) + Math.floor(y / 2)) % 2 === 0, (x, y) => ((x * y) % 2) + ((x * y) % 3) === 0,
  (x, y) => (((x * y) % 2) + ((x * y) % 3)) % 2 === 0, (x, y) => (((x + y) % 2) + ((x * y) % 3)) % 2 === 0,
];

function decodeQR(html: string): string {
  const box = Number(/<svg[^>]*viewBox="0 0 (\d+) /.exec(html)![1]);
  const n = box - 8; // 4-module quiet zone each side
  const ver = (n - 17) / 4;
  const dark = Array.from({ length: n }, () => new Array<boolean>(n).fill(false));
  const svg = html.slice(html.indexOf("<svg"), html.indexOf("</svg>"));
  for (const m of svg.matchAll(/<rect x="(\d+)" y="(\d+)" width="1" height="1"\/>/g)) dark[Number(m[2]) - 4]![Number(m[1]) - 4] = true;

  // Function modules: finders + separators + format areas, timing, alignment, version info, dark module.
  const fn = Array.from({ length: n }, () => new Array<boolean>(n).fill(false));
  const fill = (x0: number, y0: number, w: number, h: number) => { for (let y = y0; y < y0 + h; y++) for (let x = x0; x < x0 + w; x++) fn[y]![x] = true; };
  fill(0, 0, 9, 9); fill(n - 8, 0, 8, 9); fill(0, n - 8, 9, 8);
  fill(6, 0, 1, n); fill(0, 6, n, 1);
  const align = ver === 1 ? [] : (() => {
    const count = Math.floor(ver / 7) + 2;
    const step = Math.ceil((ver * 4 + 4) / (count * 2 - 2)) * 2;
    const pos = [6];
    for (let p = n - 7; pos.length < count; p -= step) pos.splice(1, 0, p);
    return pos;
  })();
  for (const [i, ax] of align.entries()) for (const [j, ay] of align.entries()) {
    if ((i === 0 && j === 0) || (i === 0 && j === align.length - 1) || (i === align.length - 1 && j === 0)) continue;
    fill(ax - 2, ay - 2, 5, 5);
  }
  if (ver >= 7) { fill(n - 11, 0, 3, 6); fill(0, n - 11, 6, 3); }

  // Format bits (copy 1, around the top-left finder): EC level and mask.
  let format = 0;
  const at = (x: number, y: number) => (dark[y]![x] ? 1 : 0);
  const bits = [...[0, 1, 2, 3, 4, 5].map((i) => at(8, i)), at(8, 7), at(8, 8), at(7, 8), ...[9, 10, 11, 12, 13, 14].map((i) => at(14 - i, 8))];
  bits.forEach((b, i) => { format |= b << i; });
  format ^= 0x5412;
  const level = ({ 1: "L", 3: "Q" } as const)[(format >> 13) as 1 | 3];
  if (!level) throw new Error(`QR: EC level bits ${format >> 13} are neither L nor Q`);
  const mask = MASKS[(format >> 10) & 7]!;

  // Codewords in zigzag order, unmasked.
  let raw = (16 * ver + 128) * ver + 64;
  if (ver >= 2) raw -= (25 * Math.floor(ver / 7 + 2) - 10) * Math.floor(ver / 7 + 2) - 55;
  if (ver >= 7) raw -= 36;
  const total = Math.floor(raw / 8);
  const words = new Array<number>(total).fill(0);
  let k = 0;
  for (let right = n - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let v = 0; v < n; v++) for (let j = 0; j < 2; j++) {
      const x = right - j;
      const y = ((right + 1) & 2) === 0 ? n - 1 - v : v;
      if (fn[y]![x] || k >= total * 8) continue;
      if (dark[y]![x] !== mask(x, y)) words[k >> 3]! |= 1 << (7 - (k & 7));
      k++;
    }
  }

  // De-interleave the data codewords (short blocks first, each one data codeword shorter).
  const nb = BLOCKS[level][ver - 1]!, ecc = ECC[level][ver - 1]!;
  const shortLen = Math.floor(total / nb) - ecc, longBlocks = total % nb;
  const blocks: number[][] = Array.from({ length: nb }, () => []);
  let w = 0;
  for (let i = 0; i <= shortLen; i++) for (let b = 0; b < nb; b++) if (i < shortLen || b >= nb - longBlocks) blocks[b]!.push(words[w++]!);
  const data = blocks.flat();

  // One byte-mode segment.
  let bit = 0;
  const read = (len: number) => { let v = 0; for (let i = 0; i < len; i++, bit++) v = (v << 1) | ((data[bit >> 3]! >> (7 - (bit & 7))) & 1); return v; };
  if (read(4) !== 0b0100) throw new Error("QR: not a byte-mode segment");
  const len = read(ver < 10 ? 8 : 16);
  return new TextDecoder().decode(Uint8Array.from({ length: len }, () => read(8)));
}
