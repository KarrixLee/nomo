// AG: OpenCode installer (plugin/scripts/opencode-install.sh), run from a copy of plugin/ so the baked root is a
// sandbox path. Config lands under the sandbox's XDG_CONFIG_HOME (or $PWD/.opencode with --project).
import { expect } from "bun:test";
import { existsSync, readdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { spec } from "../../harness";

const MARK = "\n\n<!-- nomo-opencode-install -->\n";

spec("BS-AG-330", "the installer writes the stub and seven commands with the root baked in, idempotently, and refuses what it cannot own", async (sb) => {
  const copy = sb.pluginCopy("inst");
  const root = realpathSync(copy); // pwd -P
  const install = (args: string[] = [], opts: { cwd?: string; from?: string } = {}) =>
    sb.exec([join(opts.from ?? copy, "scripts", "opencode-install.sh"), ...args], { cwd: opts.cwd });
  const cfg = sb.path("~/.config/opencode");
  const stub = join(cfg, "plugins", "nomo.js");
  const stubBytes = `// nomo-opencode-install — regenerate with ${root}/scripts/opencode-install.sh\nexport { default } from "${root}/dist/opencode.js";\n`;
  const templates = readdirSync(join(copy, "opencode-commands")).filter((n) => n.endsWith(".md")).sort();
  const expected = (n: string) => `${readFileSync(join(copy, "opencode-commands", n), "utf8").replace(/\n+$/, "").replaceAll("__NOMO_ROOT__", root)}${MARK}`;

  // A legacy singular stub from an older install is migrated away (and its now-empty dir removed).
  sb.write(join(cfg, "plugin", "nomo.js"), `export { default } from "${root}/dist/opencode.js";\n`);
  let r = await install();
  expect(r.exitCode).toBe(0);
  expect(readFileSync(stub, "utf8")).toBe(stubBytes);
  expect(templates).toHaveLength(7);
  expect(readdirSync(join(cfg, "commands")).sort()).toEqual(templates);
  for (const n of templates) expect([n, readFileSync(join(cfg, "commands", n), "utf8")]).toEqual([n, expected(n)]);
  expect(existsSync(join(cfg, "plugin"))).toBe(false);

  r = await install(); // idempotent
  expect(r.exitCode).toBe(0);
  expect(readFileSync(stub, "utf8")).toBe(stubBytes);
  for (const n of templates) expect(readFileSync(join(cfg, "commands", n), "utf8")).toBe(expected(n));

  writeFileSync(stub, "export default { mine: true };\n");
  r = await install();
  expect(r.exitCode).toBe(1);
  expect(r.stderr).toStartWith("opencode-install: ");
  expect(readFileSync(stub, "utf8")).toBe("export default { mine: true };\n");
  r = await install(["--force"]);
  expect(r.exitCode).toBe(0);
  expect(readFileSync(stub, "utf8")).toBe(stubBytes);

  expect((await install(["--bogus"])).exitCode).toBe(2);

  const project = join(sb.root, "proj");
  sb.write(join(project, "README"), "");
  r = await install(["--project"], { cwd: project });
  expect(r.exitCode).toBe(0);
  expect(readFileSync(join(project, ".opencode", "plugins", "nomo.js"), "utf8")).toBe(stubBytes);
  expect(readdirSync(join(project, ".opencode", "commands")).sort()).toEqual(templates);

  // Refusals: a root that cannot be quoted, no built bundle, a template that lost its placeholder.
  rmSync(cfg, { recursive: true });
  const dollar = sb.pluginCopy("a$b");
  expect((await install([], { from: dollar })).exitCode).toBe(1);
  const nobundle = sb.pluginCopy("nobundle");
  rmSync(join(nobundle, "dist", "opencode.js"));
  expect((await install([], { from: nobundle })).exitCode).toBe(1);
  const noplaceholder = sb.pluginCopy("noplaceholder");
  writeFileSync(join(noplaceholder, "opencode-commands", "nomo-reset.md"), "Run nothing.\n");
  expect((await install([], { from: noplaceholder })).exitCode).toBe(1);
});
