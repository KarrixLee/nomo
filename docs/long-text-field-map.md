# Long text on the phone: field map (NOM-239)

> **Since the M13 switch-over (plugin 2.5.5) the TypeScript engine is gone from the tree.** Every `src/core/…`, `src/entries/…` and `src/qr/…` path below names that engine; read it at `2131024` (the last commit of `feat/2.5.5-rust-engine` before the switch-over) or at the `v2.5.4` tag.

Every field that can reach the phone shortened, where it is cut, how the app can tell, and how the
app gets the whole text. "Pull" means the existing full-text path: LAN `read` first, then
`GET /v1/cc/full?sessionId=&what=`. Both return the same `{content: String, complete: Bool}`.

Line numbers are for `release/2.5.4` @ fbf126e, before this change.

## Decision card (`decisionPending` blob)

| Field (blob key) | Cut at | Cap | Marker in the blob | Pull |
|---|---|---|---|---|
| Bash / shell command (`permissionDetail`) | `fitPermissionDetail` permission.ts:1463; sanity bound `MAX_DETAIL_CHARS` :1446 | whatever is left of `BLOB_FIT_CHARS` (3008 sealed base64 chars, shared.ts:301); 20 000 before the fit | `permissionDetailOmitted: <count>`; the kept text ends in "…" | `what: "permission-detail"` (permission.ts:2237), sealed with `sessionId`, `what`, `requestId` |
| Edit / Write / MultiEdit / apply_patch diff, as V4A text (`permissionDetail`) | same fit | same | `permissionDetailOmitted` | `permission-detail` (the whole V4A patch) |
| Diff preview (`diff`, `diffSummary`) | `fitPermissionDiff` permission.ts:1239, `previewDiff` :1209 | 240 chars a line (`DIFF_LINE_MAX` :1203), 1400 chars of JSON (`DIFF_PREVIEW_MAX_CHARS` :1206), then lines, then the preview, then the summary | `diff.truncated: true` | The whole patch is `permission-detail`. When the preview is cut but the V4A detail rode whole, the blob already holds the whole patch. |
| ExitPlanMode plan, Read/NotebookEdit path, WebFetch URL, WebSearch query (`permissionDetail`) | same fit | same | `permissionDetailOmitted` | `permission-detail` |
| Question text (`permissionQuestions[i].q`) | `buildPermissionQuestions` permission.ts:1428 | 240 (`QUESTION_TEXT_MAX` :1324) | **none** (only a trailing "…") | **none** |
| Option label (`permissionQuestions[i].o[j]`) | permission.ts:1431 | 60 (`PERMISSION_QUESTION_LABEL_MAX` :1326) | **none** | **none** |
| Option description (`permissionQuestions[i].d[j]`) | permission.ts:1425, ladder in `fitPermissionDetail` :1492 | 600, then 400/280/200/160/120/80 (`QUESTION_DESCRIPTION_LADDER` :1337), then all descriptions dropped | **none** | **none** |
| Option preview (`permissionQuestions[i].p[j]`) | permission.ts:1435, shed first in the fit | 600 (`QUESTION_PREVIEW_MAX` :1341), then all previews dropped | **none** | **none** |
| The whole question set (`permissionQuestions`) | `fitPermissionDetail` | dropped entirely when even the label-only picker cannot fit | **none** (key absent) | **none** |
| Question header (`h`), multi-select (`m`), Other (`x`) | not cut | — | — | — |
| Codex `request_user_input` questions | codex-remote-input.ts:298 and :313, same builder and fit | same caps; when the label-only picker cannot fit, no card is sent ("unsupported") | **none** | **none** |
| Card summary (`permissionSummary`) | `buildPermissionSummary` permission.ts:870 | 80 | trailing "…" only | none. For every tool but Bash the summary repeats text the card also carries whole (first question, path, URL). For Bash it is the model-written description: context, not the command. Left as is. |
| Always-allow grant (`permissionGrant`) | permission.ts:469–486 | 80 per literal, 240 total, else "similar" | trailing "…" | none (a label; the rule CC applies is not cut) |

## Session blob (every frame)

| Field | Cut at | Cap | Marker | Pull |
|---|---|---|---|---|
| Plan (`plan`) | `appendFittedPlan` shared.ts:315 | 1800 (`PLAN_BLOB_TEXT_MAX_CHARS` :309) and the blob budget | the text ends in `"\n…"` (`PLAN_BLOB_TRUNCATION_MARKER`) | `what: "plan"` (hook.ts:1286), no requestId. The app re-reads the plan on every open (no gate), so the suffix only drives the "shortened" note, and a `complete:true` pull retires it. |
| Codex question row preview (`detail`) | adapter.ts:96 | 240 (`USER_INPUT_DETAIL_MAX` :65) | trailing "…" | none needed: the row only says what is needed; the answerable card is the decision card above |
| Title (`title`) | `truncateOnWord` adapter.ts:279 | 80 | trailing "…" | none (a label) |
| Branch (`branch`) | shared.ts:949 | 60 | — | none (a label) |
| Debug (`dbg`) | shared.ts:39 | 200 | — | none (diagnostics) |

## Known limit, by design

A `Write` that overwrites a file larger than 2 MiB (`OVERWRITE_DIFF_MAX_BYTES` permission.ts:1123),
or a binary one, gets no diff at all: the detail is the path, like GitHub's "too large to show".
Nothing was cut, so nothing is pulled.

## The change (NOM-239)

Questions get the same treatment commands and diffs already have.

**Blob marker.** A new decision-card key, `permissionQuestionsTruncated: true`, sealed LAST (after
`permissionGrant` and the card tail). It is present only when the wire question set differs in any
way from the uncut one: a question, label, description or preview was cut, descriptions or previews
were shed, or the whole `permissionQuestions` key was dropped. It is absent otherwise, never `false`.
The fit measures the frame with the key included, so the blob still fits `BLOB_FIT_CHARS`.

**Full text.** `what: "permission-questions"`. `content` is a STRING: the uncut question array,
JSON-encoded, with the same keys in the same order as the blob (`q, h, m, o, d, p, x`), built by the
same `buildPermissionQuestions` with the caps off. Same length and order as the blob's array (one
filter, `usableQuestions`), so index `i` is the same question in both.

Sealed plaintext, identical in shape to `permission-detail`:

```json
{"sessionId":"<sid>","what":"permission-questions","requestId":"<hold id>","content":"[{\"q\":…}]","complete":true}
```

`complete` is always `true` for questions: a question set whose JSON would pass the 262 144-character
plaintext cap is not uploaded at all (cutting JSON would make it unreadable), so the app keeps the
preview.

**LAN `read`.** Accepts `what: "permission-questions"`. For `permission-detail` and
`permission-questions` the reply now also echoes the hold's `requestId`:
`{ok:true, content, complete, requestId}`. `plan` replies are unchanged.

**Answers.** Unchanged. The plugin re-maps the phone's answer onto the ORIGINAL labels and accepts
both the 60-char wire label and the full label (permission.ts:692). Echo the blob's label: a full
label longer than 500 chars (`ANSWER_MAX`) is refused, and the hold is released to the Mac.

**Free pairing.** Uploads nothing, as for plans and details.

**Server.** `/v1/cc/full` keeps a closed list of `what` values (`server/src/fulltext.ts:50`,
`WHATS = ["plan", "permission-detail", "activity"]`). Until `"permission-questions"` is added there,
the worker answers the questions upload and pull with 400, and only the LAN read serves them. Nothing
else on the route changes: 24 h TTL, the 30/min park and 60/min pull buckets, the 1.4 M blob ceiling and
the lapsed-pairing 403 all apply as they do to `permission-detail`.

**Vectors.** `src/core/full-text-vectors.json`: seal → open cases for `permission-questions`,
`permission-detail` and `plan`, including every rejection the app must mirror (`openFullText` in
`src/core/shared.ts`).

**Server status (30 Nov).** The allow-list change is merged to `dev` and live on STAGING
(api-status#136, a7b0a035). Production is the owner's deploy.
