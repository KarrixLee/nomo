/** OpenCode approvals — the purple hand, on two channels.
 *
 *  OpenCode blocks on a human in two distinct ways, and OpenCode itself models them as peer states
 *  ("awaiting permission" / "awaiting answer"):
 *
 *    permission.asked  {id, sessionID, permission, patterns, metadata, tool}
 *      → POST /permission/{id}/reply  {"reply":"once"|"always"|"reject"}
 *    question.asked    {id, sessionID, questions[], tool}
 *      → POST /question/{id}/reply    {"answers":[["Red"]]}     (option LABELS, verbatim)
 *      → POST /question/{id}/reject   (no body)                 — NEVER /session/{id}/abort
 *
 *  All three go out over `input.client`, NEVER over `input.serverUrl` — see `ocPost`, which is where
 *  the whole reason lives. `serverUrl` is a fabricated `http://localhost:4096` whenever OpenCode has no
 *  TCP listener, which is every TUI session, which is nearly every session.
 *
 *  To the PHONE they are both one thing: a decisionPending frame with Allow/Deny (or an option list).
 *  The decision transport — the /v1/cc/decision POST, the hold, the 3 s poll, the LAN loopback, the
 *  gone-strike caps, the on-disk hold marker, the fail-open posture — is agent-blind and lives in the
 *  engine: this module builds a synthesized hook stdin, asks the bridge to hold it (bridge.ts → the
 *  engine's shared hold), and translates the ONE decision line it answers back into an OpenCode call.
 *  There is no parallel hold machine here, and there must never be one.
 */

import { request as httpRequest } from "node:http";
import { request as httpsRequest } from "node:https";
import { homedir } from "node:os";
import type { Bridge } from "./bridge";

/** PINNED CROSS-REPO CONTRACT: the tool name of an OpenCode question card (see ocDecisionRequest). */
export const OPENCODE_QUESTION_TOOL = "question";

// ── The grant (`permissionGrant`): display-only, what an Always-allow tap REALLY grants ─────────────
// Wire format (README "Approval holds"): "" | entry ("\n" entry)*, entry = kind | kind ":" literal. The
// literal has no control characters and is capped; the phone shows it verbatim and an unknown kind as
// "similar". The engine's own copy (for Claude Code's suggestions) lives in the hold; this is OpenCode's.
const GRANT_LITERAL_MAX = 80;
const GRANT_MAX = 240;

/** One entry: `kind` or `kind:literal` (control chars → space, literal capped). Pure. */
export function grantEntry(kind: string, literal?: string): string {
  if (literal === undefined) return kind;
  const clean = literal.replace(/[\u0000-\u001f\u007f]/g, " ");
  if (clean.length === 0) return "similar";
  return `${kind}:${clean.length <= GRANT_LITERAL_MAX ? clean : `${clean.slice(0, GRANT_LITERAL_MAX - 1)}…`}`;
}

/** Entries → the wire value: deduped, "\n"-joined; any `similar`, or a value over the cap, is `similar`. Pure. */
export function joinGrant(entries: string[]): string {
  const uniq = [...new Set(entries.filter((e) => e.length > 0))];
  if (uniq.includes("similar")) return "similar";
  const out = uniq.join("\n");
  return out.length <= GRANT_MAX ? out : "similar";
}

/** `/Users/me/x` → `~/x` (display only). */
function tildePath(path: string, home: string): string {
  return home && (path === home || path.startsWith(`${home}/`)) ? `~${path.slice(home.length)}` : path;
}

/** `dir:<path>` for one folder, `dirs:<N>` for more. */
function foldersGrant(dirs: string[], home: string = homedir()): string {
  if (dirs.length === 0) return "";
  return dirs.length === 1 ? grantEntry("dir", tildePath(dirs[0], home)) : grantEntry("dirs", String(dirs.length));
}

/** One pending human decision, normalized across the two channels. */
export interface OcDecisionRequest {
  kind: "permission" | "question";
  /** `per_…` / `que_…` — from `properties.id` on the ASKED event (it is `properties.requestID` on the
   *  replied/rejected ones; see ocResolvedRequestId). */
  id: string;
  sessionID: string;
  /** The tool name the phone's card layout keys off: `OPENCODE_QUESTION_TOOL` for a question, and a
   *  Claude-side tool name for a permission (see PERMISSION_TOOL). */
  toolName: string;
  toolInput: Record<string, unknown>;
  /** OPTIONAL detail line, for a permission with no PERMISSION_TOOL entry: its `patterns` joined, which
   *  is the only place the target (a path, a glob, an MCP argument) is stated. Absent for a mapped
   *  permission — `buildPermissionDetail` already derives that one from `toolInput` — and absent when
   *  there are no patterns, so the card degrades to the bare name exactly as before. NOT truncated
   *  here: `permissionDetail` is uncapped by contract and `fitPermissionDetail` applies the frame's
   *  real ceiling at the seal site (see buildPermissionDetail's header). */
  detail?: string;
  /** What an `always` reply really grants, for the card's Always-allow label (`permissionGrant`):
   *  built from the request's `always` patterns (ocGrantText). Permissions only. */
  grant?: string;
  /** OpenCode 2.x only: what an `always` reply SAVES FOR THE PROJECT (its `save` patterns, the same
   *  shapes 1.x's `always` had), for the card's `permissionProjectGrant`. `grant` stays "" on 2.x, so an
   *  older app — whose OpenCode label says "(until OpenCode restarts)" — keeps hiding Always allow. */
  projectGrant?: string;
  /** OpenCode 2.x: a deny may carry the user's note (`permission.reply({decision:"reject", message})`
   *  reaches the model as a CorrectedError and it keeps working). 1.x keeps the bare reject. */
  v2?: boolean;
  /** OpenCode's own `questions` array, kept verbatim so the answers round-trip can re-find each
   *  question's original option labels. Questions only. */
  questions?: unknown[];
  /** OpenCode 2.x: a form the phone cannot answer (see v2.ts ocForm). Shown as waiting, never held. */
  onComputer?: true;
}

/** What to send back to OpenCode. `body` absent = a bodyless POST (the question reject route). */
export interface OcReply {
  /** Route-relative, NO leading slash — `ocPost` adds one for the client transport and resolves it
   *  against `serverUrl` (a URL ending in "/") for the fallback. */
  path: string;
  body?: unknown;
}

function asRecord(value: unknown): Record<string, unknown> | undefined {
  return typeof value === "object" && value !== null ? value as Record<string, unknown> : undefined;
}

function asString(value: unknown): string | undefined {
  return typeof value === "string" && value.length > 0 ? value : undefined;
}

/** OpenCode permission name → the tool name (and tool_input shape) the phone's card already knows how
 *  to render. `buildPermissionSummary` / `buildPermissionDetail` are tool-name switches, so this is
 *  the whole difference between a card that says "example.com" and one that says "webfetch".
 *
 *  OpenCode's OTHER permission names (`grep`, `glob`, `skill`, `task`, `external_directory`,
 *  `doom_loop`, an MCP tool id) have no entry here, so the card's SUMMARY stays the bare permission
 *  name — the shared summary switch has no generic arm to put `patterns` in, and adding one would
 *  change what an unknown Claude/Codex MCP tool renders as, which is not this feature's business.
 *  Their `patterns` do reach the card, as the DETAIL line: `ocDecisionRequest` joins them into
 *  `OcDecisionRequest.detail`, which `runOcApproval` hands to the hold as `deps.detail` — an
 *  OpenCode-only override of `buildPermissionDetail`, so nothing about Claude/Codex moves. That
 *  matters most for `external_directory`, where the pattern IS the path being granted and an "Allow"
 *  with no detail line grants access the user never saw. */
const PERMISSION_TOOL: Record<string, { name: string; input: (props: OcPermissionProps) => Record<string, unknown> }> = {
  // OpenCode's `metadata:{command}` is Codex's `shell` tool_input exactly; `patterns` is the same
  // command when metadata is missing.
  bash: { name: "shell", input: (p) => ({ command: asString(p.metadata.command) ?? p.patterns.join(" ") }) },
  edit: { name: "Edit", input: (p) => ({ file_path: asString(p.metadata.filepath) ?? p.patterns[0] }) },
  read: { name: "Read", input: (p) => ({ file_path: asString(p.metadata.uri) ?? p.patterns[0] }) },
  webfetch: { name: "WebFetch", input: (p) => ({ url: asString(p.metadata.url) ?? p.patterns[0] }) },
  websearch: { name: "WebSearch", input: (p) => ({ query: asString(p.metadata.query) ?? p.patterns[0] }) },
};

interface OcPermissionProps {
  metadata: Record<string, unknown>;
  patterns: string[];
}

/** Normalize a `permission.asked` / `question.asked` event into one pending decision, or null for
 *  every other event. Reads `unknown` and narrows by hand — the published `Event` union is stale and
 *  the SSE frames carry no `event:` line, so the JSON `type` field is the only discriminator. */
export function ocDecisionRequest(event: unknown): OcDecisionRequest | null {
  const e = asRecord(event);
  const type = asString(e?.type);
  const properties = asRecord(e?.properties);
  if (!type || !properties) return null;
  const id = asString(properties.id);
  const sessionID = asString(properties.sessionID);
  if (!id || !sessionID) return null;

  if (type === "permission.asked") {
    const permission = asString(properties.permission) ?? "permission";
    const patterns = Array.isArray(properties.patterns)
      ? properties.patterns.filter((p): p is string => typeof p === "string")
      : [];
    const metadata = asRecord(properties.metadata) ?? {};
    const mapped = PERMISSION_TOOL[permission];
    // The join matches the `bash` arm's own `patterns.join(" ")` — one line, and it is what an `always`
    // reply persists as the rule.
    const detail = mapped ? undefined : asString(patterns.join(" ").trim());
    const always = Array.isArray(properties.always)
      ? properties.always.filter((p): p is string => typeof p === "string" && p.length > 0)
      : [];
    // `save` is only ever present on a 2.x request (v2.ts always sets it, possibly []): 1.x has `always`.
    const save = Array.isArray(properties.save)
      ? properties.save.filter((p): p is string => typeof p === "string" && p.length > 0)
      : undefined;
    return {
      kind: "permission",
      id,
      sessionID,
      toolName: mapped?.name ?? permission,
      toolInput: mapped ? mapped.input({ metadata, patterns }) : {},
      ...(detail ? { detail } : {}),
      grant: ocGrantText(permission, always),
      ...(save ? { projectGrant: ocGrantText(permission, save), v2: true } : {}),
    };
  }

  if (type === "question.asked") {
    const questions = Array.isArray(properties.questions) ? properties.questions : [];
    if (questions.length === 0) return null; // nothing to render, nothing to answer
    // PINNED CROSS-REPO CONTRACT — the tool name is the LITERAL string `question`, OpenCode's own
    // spelling. iOS keys its question matrix off exactly this (`CCEnvelopeCrypto.opencodeToolName`), so
    // a prettified label, `question.asked`, or the question text itself would drop the card back to the
    // ordinary Allow/Deny matrix: no answer options, and no turn-ending Dismiss warning.
    //
    // OpenCode's QuestionInfo is {question, header, options:[{label, description}], multiple} — what the
    // engine's `usable_questions` / `answer_line` parse, but for the name of the last one.
    return {
      kind: "question", id, sessionID, toolName: OPENCODE_QUESTION_TOOL,
      toolInput: { questions: questions.map(cardQuestion) }, questions,
      ...(properties.onComputer === true ? { onComputer: true as const } : {}),
    };
  }

  return null;
}

/** A question's option labels, as OpenCode sent them. */
function labelsOf(question: Record<string, unknown> | undefined): string[] {
  return (Array.isArray(question?.options) ? question.options : [])
    .map((o) => asString(asRecord(o)?.label))
    .filter((l): l is string => l !== undefined);
}

/** Does OpenCode take the user's own words here? Its `custom`, which is on unless it says false. */
const takesText = (question: Record<string, unknown> | undefined): boolean => question?.custom !== false;

/** One OpenCode question as the card reads it: `multiple` is the engine's `multiSelect`, and `custom` its
 *  `isOther` (the phone may offer a typed answer). The phone joins its
 *  picks with ", ", so a label with a comma in it cannot be told apart in a joined answer: such a question
 *  stays single-pick on the phone, where one pick is still a true answer. */
function cardQuestion(raw: unknown): unknown {
  const question = asRecord(raw);
  if (!question) return raw;
  const multiSelect = question.multiple === true && !labelsOf(question).some((label) => label.includes(","));
  return {
    ...question,
    ...(multiSelect ? { multiSelect } : {}),
    ...(takesText(question) ? { isOther: true } : {}),
  };
}

/** "*" alone → every request of that permission. */
const OC_ALL: Record<string, string> = {
  edit: "edits", read: "reads", webfetch: "fetches", websearch: "searches", bash: "commands",
};

/** What OpenCode's `always` reply approves, as a `permissionGrant` (see grantEntry). OpenCode (1.18.15,
 *  packages/opencode/src/permission/index.ts `reply`) pushes one `{permission, pattern, action:"allow"}`
 *  rule per entry of the request's `always` array into the project instance's in-memory `approved`
 *  list — kept until OpenCode restarts, shared by every session of that project (its own TUI says
 *  "until OpenCode is restarted"). Shapes: bash → "<arity prefix> *" per command (tool/shell.ts);
 *  edit/read/webfetch → ["*"]; external_directory → the folder glob. [] → "" (the tap approves once).
 *  Pure. */
export function ocGrantText(permission: string, always: string[], home?: string): string {
  if (always.length === 0) return "";
  if (always.includes("*")) return OC_ALL[permission] ?? grantEntry("tool", permission);
  if (permission === "bash") return joinGrant(always.map((p) => grantEntry("cmd", p.replace(/ \*$/, ""))));
  if (permission === "external_directory") return foldersGrant(always.map((p) => p.replace(/\/\*+$/, "")), home);
  return "similar"; // any other pattern list (e.g. a skill name): honest but unnamed
}

/** The id a `permission.replied` / `question.replied` / `question.rejected` retires. FIELD-NAME TRAP:
 *  it is `properties.requestID` on all three, and `properties.id` on the asked events. */
export function ocResolvedRequestId(event: unknown): string | null {
  const e = asRecord(event);
  const type = asString(e?.type);
  if (type !== "permission.replied" && type !== "question.replied" && type !== "question.rejected") return null;
  return asString(asRecord(e?.properties)?.requestID) ?? null;
}

/** Rebuild OpenCode's `answers: string[][]` from the answers map CC's decision line carries.
 *
 *  The map is keyed by the ORIGINAL question text and valued by an ORIGINAL option label (multi-select
 *  arrives as the ", "-joined form — see answerLine/resolveAnswer). OpenCode wants one inner array per
 *  question, IN ORDER, holding the labels VERBATIM (not indices); an empty inner array is a legal
 *  "Unanswered". Iterating OpenCode's OWN questions array — not the map — is what keeps the positions
 *  right when `usableQuestions` skipped an entry (no text, or no usable option).
 *
 *  The whole value is tried as ONE label first, exactly like resolveAnswer: an option label may itself
 *  contain ", ", and splitting it would send OpenCode two labels that never existed.
 *
 *  Where the question takes typed words ([takesText]), what is not a label is the user's own answer: the
 *  whole value on a single pick, and on a multi-pick whatever follows the leading labels, as one answer.
 *  Otherwise null when any pick is not one of that question's own options, or a single pick got several. */
export function ocAnswers(questions: unknown[], map: Record<string, unknown>): string[][] | null {
  const answers: string[][] = [];
  for (const raw of questions) {
    const question = asRecord(raw);
    const text = asString(question?.question);
    const picked = text !== undefined && Object.hasOwn(map, text) ? asString(map[text]) : undefined;
    const labels = labelsOf(question);
    let picks = picked === undefined ? [] : labels.includes(picked) ? [picked] : picked.split(", ");
    if (takesText(question) && picked && !labels.includes(picked)) {
      const typedFrom = picks.findIndex((pick) => !labels.includes(pick));
      if (question?.multiple !== true) picks = [picked];
      else if (typedFrom >= 0) picks = [...picks.slice(0, typedFrom), picks.slice(typedFrom).join(", ")];
    } else if (!picks.every((pick) => labels.includes(pick))) return null;
    if (new Set(picks).size !== picks.length) return null;
    if (picks.length > 1 && question?.multiple !== true) return null;
    answers.push(picks);
  }
  return answers;
}

/** The message permission.ts's plain-Deny line always carries (DENY_HSO). Not a note. */
const OC_PLAIN_DENY_MESSAGE = "Denied from phone";

/** Translate the ONE decision line `runPermissionHook` emitted into the OpenCode call it means.
 *
 *  | phone answer                          | permission channel | question channel        |
 *  |---------------------------------------|--------------------|-------------------------|
 *  | Deny (`behavior:"deny"`)              | reply `reject`     | `/reject` (no body)     |
 *  | Allow (bare `behavior:"allow"`)       | reply `once`       | (never emitted — held)  |
 *  | Always allow (+`updatedPermissions`)  | reply `always`     | (never emitted — held)  |
 *  | Answer (`updatedInput.answers`)       | (never emitted)    | reply `{answers:[[…]]}` |
 *
 *  Null for "the hook emitted nothing" — the released / expired / fail-open exits, which mean the user
 *  answers at the Mac. We must NOT invent a reply for those: the TUI dialog is still up and OpenCode's
 *  own request stays pending, which is exactly the intended degraded mode.
 *
 *  A deny MESSAGE is dropped on 1.x: there a `message` turns the tool's `RejectedError` into a
 *  `CorrectedError`, a different outcome than the user was told. On 2.x that IS the documented
 *  deny-with-feedback (the model reads the note and keeps working), so a real note is sent there —
 *  never the frozen "Denied from phone" placeholder a plain Deny carries. */
export function ocReplyFor(request: OcDecisionRequest, line: string | undefined): OcReply | null {
  if (line === undefined) return null;
  let decision: Record<string, unknown> | undefined;
  try {
    const parsed = asRecord(JSON.parse(line));
    decision = asRecord(asRecord(parsed?.hookSpecificOutput)?.decision);
  } catch { return null; } // a line we cannot parse is a line we must not act on
  if (!decision) return null;

  if (request.kind === "question") {
    if (decision.behavior === "deny") return { path: `question/${request.id}/reject` };
    const answers = asRecord(asRecord(decision.updatedInput)?.answers);
    if (decision.behavior === "allow" && answers) {
      const picks = ocAnswers(request.questions ?? [], answers);
      return picks && { path: `question/${request.id}/reply`, body: { answers: picks } };
    }
    return null; // a bare allow on a question never reaches here (emitDecision releases it) — belt and braces
  }

  if (decision.behavior === "deny") {
    // 2.x only: a real note rides along. The plain-Deny line always carries the frozen placeholder,
    // which is not the user's words and must stay a bare reject (it ends the step, as a TUI deny does).
    const note = typeof decision.message === "string" ? decision.message.trim() : "";
    return request.v2 && note.length > 0 && note !== OC_PLAIN_DENY_MESSAGE
      ? { path: `permission/${request.id}/reply`, body: { reply: "reject", message: note } }
      : { path: `permission/${request.id}/reply`, body: { reply: "reject" } };
  }
  if (decision.behavior !== "allow") return null;
  // `updatedPermissions` is the always-allow marker: allowAlwaysLine adds it, allowLine never does.
  const always = Array.isArray(decision.updatedPermissions) && decision.updatedPermissions.length > 0;
  return { path: `permission/${request.id}/reply`, body: { reply: always ? "always" : "once" } };
}

// ---- the reply transport --------------------------------------------------------------------

/** The generated SDK's low-level request seam, hanging off every `OpencodeClient` as `_client`. */
type HeyApiPost = (o: { url: string; body?: unknown }) => Promise<{ response?: { status?: number } }>;

/** Resolve the ONE way to POST a reply to OpenCode, or undefined when there is no route at all.
 *
 *  `input.client` FIRST, ALWAYS — `input.serverUrl` IS A LIE IN THE TUI. The TUI runs its server
 *  in-process with no TCP listener (`cli/cmd/tui.ts` mounts it at "http://opencode.internal" over a
 *  worker fetch), so `Server.url` is undefined and OpenCode's own getter hands us
 *  `http://localhost:4096` — a plausible URL with nothing bound to it. A plain fetch there THROWS, and
 *  that is exactly how every phone answer was lost on the primary (TUI) configuration: the trace shows
 *  `oc-replied … status:0 error:"Error"`. It only ever worked under `opencode serve`/`--port`, the one
 *  shape where `Server.url` is real. `client` is correct in BOTH worlds: with no listener OpenCode
 *  constructs it with a `fetch` that calls the in-process app handler directly, and it also carries the
 *  `ServerAuth` basic-auth header (OPENCODE_SERVER_PASSWORD) that a raw fetch has never sent.
 *
 *  VERIFIED LIVE on 1.18.15: the typed client has NO `permission` or `question` namespace — the only
 *  permission method on it is `postSessionIdPermissionsPermissionId`, a stale `/session/{id}/
 *  permissions/{permissionID}` route that is not what `permission.asked` is answered on. The supported
 *  seam is therefore the hey-api client under `_client`, whose `.post({url, body})` is literally what
 *  every generated namespace method calls; it defaults to a JSON body serializer, drops the
 *  Content-Type when there is no body (the /reject route), and does NOT throw on a non-2xx — the real
 *  status is on `.response`.
 *
 *  The fallback is STRUCTURAL, not a retry: taken only when that seam is missing (an SDK reshape),
 *  never because a client POST failed. Re-firing a failed reply at the bogus localhost:4096 would just
 *  swap one lost answer for a lost answer plus a double-reply risk. */
export type OcPoster = ((reply: OcReply) => Promise<{ via: OcVia; status: number }>) & { via: OcVia };
export type OcVia = "client" | "url";

/** POST one reply to `url` over plain node:http(s) — the `serverUrl` fallback's transport. Resolves the
 *  status; rejects on a transport failure (`TimeoutError` past 2 s). */
export type UrlPoster = (url: URL, body: unknown) => Promise<number>;
export const postUrl: UrlPoster = (url, body) => new Promise((resolve, reject) => {
  const data = body === undefined ? undefined : JSON.stringify(body);
  const req = (url.protocol === "https:" ? httpsRequest : httpRequest)(url, {
    method: "POST",
    headers: data === undefined ? {} : { "content-type": "application/json", "content-length": Buffer.byteLength(data) },
  }, (res) => { res.resume(); resolve(res.statusCode ?? 0); });
  const timer = setTimeout(() => req.destroy(Object.assign(new Error("timed out"), { name: "TimeoutError" })), 2000);
  req.on("close", () => clearTimeout(timer));
  req.on("error", reject);
  req.end(data);
});

export function ocPost(
  client: unknown, serverUrl: string | undefined, postFn: UrlPoster = postUrl,
): OcPoster | undefined {
  const post = (client as { _client?: { post?: HeyApiPost } } | null | undefined)?._client?.post;
  if (typeof post === "function") {
    // `via` is on the FUNCTION too so a caller tracing a THROW can name the transport honestly
    // instead of re-guessing it from `client` (present ≠ used — the seam may be missing).
    return Object.assign(async (reply: OcReply) => {
      const res = await post({
        url: `/${reply.path}`,
        ...(reply.body === undefined ? {} : { body: reply.body }),
      });
      const status = res?.response?.status;
      // No Response object at all means the transport never completed; make that a throw so the
      // caller traces it as status 0 + error rather than as a silent success.
      if (typeof status !== "number") throw new Error("opencode client returned no response");
      return { via: "client" as const, status };
    }, { via: "client" as const });
  }
  if (!serverUrl) return undefined;
  return Object.assign(async (reply: OcReply) => {
    const status = await postFn(new URL(reply.path, serverUrl), reply.body);
    return { via: "url" as const, status };
  }, { via: "url" as const });
}

// ---- running one hold -----------------------------------------------------------------------

export interface OcApprovalOptions {
  /** The engine: the hold itself runs there, and every trace line goes there. */
  bridge: Bridge;
  /** `input.client` — OpenCode's own `OpencodeClient`. THE reply transport; see `ocPost`. */
  client?: unknown;
  /** `input.serverUrl` stringified — a URL ending in "/", e.g. "http://127.0.0.1:4396/". Only used
   *  when `client` carries no request seam, and NOT trustworthy on its own: under the TUI it is a
   *  fabricated `http://localhost:4096` with nothing listening (see `ocPost`). */
  serverUrl?: string;
  /** The plugin instance's pinned directory, for the blob's folder identity. */
  cwd?: string;
  /** The decision id the phone answers against. Generated by the CALLER so it can retire this hold
   *  later (bridge `resolve`). It is also the hold's marker discriminator: every OpenCode hold of one
   *  server shares one bridge process, so the pid alone cannot tell two concurrent holds apart. */
  requestId: string;
  /** Extra keys sealed last on the card: 2.x's `controls`. The request's own `projectGrant` is added here
   *  as `permissionProjectGrant`. */
  cardExtra?: Record<string, unknown>;
  postFn?: UrlPoster;
}

/** How one hold ended, for the caller that owns the row afterwards. */
export interface OcApprovalResult {
  /** The phone's decision was emitted — the one exit on which the hold itself re-sealed the session
   *  record as working. */
  answered: boolean;
  /** The worker GRANTED the hold (its marker was stamped), so the hold's own exit settle wrote the
   *  record. False = paused, refused by the worker, the POST never landed, or the bridge died: no card
   *  settle ran, and nothing has painted the row. */
  granted: boolean;
  /** The local no-hold switch (or a free pairing) stepped the hold aside: the row is the caller's to
   *  paint as plain needsAttention, and OpenCode's own dialog takes the prompt. */
  delegated: boolean;
  /** The phone decided, but OpenCode did not take it (refused, or the call failed): its prompt may still
   *  be up, though the hold left the row working. */
  lost?: true;
}

/** The card's 2.x tail: `permissionProjectGrant` (omitted when the request saves nothing) + `cardExtra`.
 *  Undefined for 1.x with no extras, so its card stays byte-identical. */
function ocCardExtra(request: OcDecisionRequest, extra?: Record<string, unknown>): Record<string, unknown> | undefined {
  const out = { ...(request.projectGrant ? { permissionProjectGrant: request.projectGrant } : {}), ...extra };
  return Object.keys(out).length > 0 ? out : undefined;
}

/** Hold ONE OpenCode decision on the phone (in the engine), then reply to OpenCode with the answer.
 *
 *  Never throws and never blocks the event firehose: the caller starts this detached (a permission hold
 *  is unbounded by design — the phone owns the dialog) and OpenCode's own TUI dialog stays up the whole
 *  time, so an unanswered hold degrades to "answer at your Mac" rather than wedging anything. A bridge
 *  that dies mid-hold answers nothing: no reply is posted, OpenCode's prompt stays. */
export async function runOcApproval(request: OcDecisionRequest, o: OcApprovalOptions): Promise<OcApprovalResult> {
  const trace = (event: Record<string, unknown>): void => o.bridge.trace(event);
  // The synthesized hook stdin. `permission_mode` and `agent_id` are ABSENT on purpose: absent mode is
  // the interactive arm (the hold), and an agent_id would take the subagent pass-through. The Codex
  // reviewer gate is `agent === "codex"` only, so "opencode" never reaches it either.
  const input = JSON.stringify({
    session_id: request.sessionID,
    ...(o.cwd ? { cwd: o.cwd } : {}),
    hook_event_name: "PermissionRequest",
    tool_name: request.toolName,
    tool_input: request.toolInput,
  });
  const cardExtra = ocCardExtra(request, o.cardExtra);
  const held = await o.bridge.hold({
    requestId: o.requestId,
    input,
    // The card's detail line for a permission the shared switch cannot render — see PERMISSION_TOOL's
    // header. Undefined for every mapped one.
    ...(request.detail !== undefined ? { detail: request.detail } : {}),
    ...(request.grant !== undefined ? { grant: request.grant } : {}),
    ...(cardExtra ? { cardExtra } : {}),
  });
  if (!held) return { answered: false, granted: false, delegated: false }; // fail open — OpenCode's dialog is still up
  const { granted, delegated } = held;
  const line = held.line ?? undefined;
  const reply = ocReplyFor(request, line);
  if (!reply) {
    trace({ event: "oc-no-reply", kind: request.kind, id: request.id });
    return { answered: line !== undefined, granted, delegated, ...(line !== undefined ? { lost: true as const } : {}) };
  }
  const post = ocPost(o.client, o.serverUrl, o.postFn);
  if (!post) { trace({ event: "oc-replied", kind: request.kind, id: request.id, path: reply.path, status: 0, via: "none", error: "NoTransport" }); return { answered: true, granted, delegated, lost: true }; }
  try {
    const { status } = await post(reply);
    trace({ event: "oc-replied", kind: request.kind, id: request.id, path: reply.path, via: post.via, status });
    if (status >= 400) return { answered: true, granted, delegated, lost: true };
  } catch (e) {
    // The answer is lost and OpenCode is still blocked — but its own dialog never went away, so the
    // user can still answer at the Mac. Silence is the contract; never surface into the editor.
    // `status:0` is the THREW case and is not a status — an HTTP failure arrives as a real status.
    trace({
      event: "oc-replied", kind: request.kind, id: request.id, path: reply.path, status: 0,
      via: post.via,
      error: (e as { name?: string })?.name ?? "Error",
      // A question's error can quote the answer or the options: its name is enough.
      ...(request.kind === "question" ? {} : { message: String((e as { message?: unknown })?.message ?? "").slice(0, 200) }),
    });
    return { answered: true, granted, delegated, lost: true };
  }
  return { answered: true, granted, delegated };
}
