# Estimation (`autosched-estimate`)

Predict the total effort (hours) of each open issue from its content and the
history of past tickets whose real worked time is known from work intervals.

```mermaid
flowchart LR
  I[issue content] -->|LLM, JSON| A[normalized aspects]
  A -->|embeddings| E[vectors per aspect]
  E --> F[features: PCA per aspect + numeric]
  W[work intervals: Split hours] --> Y[labels ln hours]
  F & Y --> M[model: GBM / kNN / prior]
  M --> P[estimate hours + p10/p90]
```

## 0. Budget and caching (normative)

Every paid call (LLM extraction, embedding) is cached, and so is every
intermediate step, so a re-run costs nothing unless inputs changed.

| Step | Cache key | Stored in |
| --- | --- | --- |
| Aspect extraction | `sha256(issue content) + chat_model + prompt_version` | `estimate_aspect` (`content_hash` covers all three) |
| Embedding | `sha256(aspect text) + embedding_model` — keyed by the **text**, not the issue, so identical aspect texts (across issues or after an issue edit that did not change that aspect) are embedded once | `embedding` (lookup by text hash first) |
| PCA + feature matrix | `model_version` = hash of (training set ids + their labels on the coarse grid of §0.1 + chat model + prompt version + embedding model + feature code version) | `model_artifact` blob |
| Trained model + CV metrics | same `model_version` — retraining is skipped when unchanged | `model_artifact` |
| Predictions | `(issue content_hash, model_version)` — only recomputed when either changes | `estimate` |

### 0.1 What `model_version` moves on

Refitting is the expensive step of the pipeline (a full cross-validation and a
GBM fit: minutes on a real history), so `model_version` moves only when the
training set changed *meaningfully*:

- **Labels** enter it quantised: `ln(hours)` rounded to a `1/16` step
  (`LABEL_GRID`, ≈6.4 % relative). A re-derived interval whose hours land in
  the same step is the same label and does not retrain; hours genuinely moved
  between tickets do. The tolerance is relative like the step: about ±2 min on
  a one-hour label, ±30 s on a fifteen-minute one.
- **The set of examples** enters it: a new label, a lost label, a ticket that
  became completed, all retrain.
- **The aspect texts of the examples do not enter it.** Editing one ticket
  re-extracts that ticket (1 chat call), re-embeds the texts it changed, and
  recomputes *its own* prediction — the prediction cache key is that ticket's
  content hash, so an edit is a cache miss for that ticket only. Refitting the
  model for every other ticket because one wording moved costs minutes of CPU
  and is not what the user asked for. The model then keeps the feature row the
  last fit saw for that example: a bounded drift, ended by the next retrain —
  which any change to the labels or to the set of examples brings — and the
  price of one edit costing one extraction and one prediction.
- **Everything that decides what the features mean** enters it: the chat model
  and the prompt version (they re-derive *every* aspect text), the embedding
  model (every vector is redone) and the feature code version. An artefact
  built by other code or over another vector space is never reused. These
  form the version's prefix (the *feature space*).
- **At most one refit a day** (user, 2026-10-28: "data doesn't change that
  fast"). An active artefact of the same feature space trained less than 24 h
  ago (`RETRAIN_INTERVAL`) stands in for a moved training set: predictions are
  made — and keyed — with it. The next run past the 24 h refits. A change of
  feature space always refits at once (the old model cannot read the new
  features).

Scope: a run only extracts and embeds the issues worth paying for — the
**open** ones (to predict) and the completed ones that are **labels** (§3).
Closed issues without reported work are never sent to the API.

Rules: never call the API for something already cached; batch embeddings
(≤ 64 inputs) and dedupe texts inside a batch; `max_calls_per_run` of
Settings › Estimation (default 500) caps paid calls per run — exceeding it stops
the run with a clear message (no silent partial skipping); `--dry-run` prints
exactly how many chat and embedding calls (and input tokens, estimated as
chars/4) a run would make, and the run report prints calls made vs cache
hits. A migration may add a `text_hash` column/index to `embedding` for the
text-keyed lookup.

## 1. Aspect extraction (LLM)

OpenRouter chat completions `POST https://openrouter.ai/api/v1/chat/completions`,
model `config.openrouter.chat_model` (default `deepseek/deepseek-v4.1-flash`),
`temperature: 0`, `response_format: { "type": "json_object" }`.

Input: title, description (truncate 6000 chars), labels, team key, project,
parent title, children titles (≤ 30), Linear estimate if any. The prompt asks
for **normalized, English, implementation-agnostic** descriptions so that
similar work maps to similar text regardless of wording/language:

```json
{
  "outcome":         "One sentence: the concrete deliverable when done.",
  "work_type":       "one of feature|bugfix|research|devops|refactor|design|content|admin|meeting|support|planning, then a short justification",
  "technical_scope": "Systems, layers, technologies touched (e.g. 'Django REST API, PostgreSQL migration, SvelteKit form').",
  "complexity":      "Unknowns, risks, external dependencies, number of distinct steps.",
  "domain":          "Business / client context in generic terms.",
  "size_hint":       "XS|S|M|L|XL",
  "uncertainty":     "low|medium|high"
}
```

Stored in `estimate_aspect` (one row per aspect key, including `size_hint`
and `uncertainty`), keyed by `content_hash = sha256(every prompt input: title,
description, labels, team key, project, parent title, children titles, Linear
estimate)` (plus chat model + prompt version, §0); re-extract only when the hash changes. Invalid
JSON → one retry with the error appended, then skip the issue (logged).

## 2. Embeddings

`POST https://openrouter.ai/api/v1/embeddings` with
`config.openrouter.embedding_model` (default `openai/text-embedding-3-small`; widely allowed by OpenRouter provider policies, unlike `qwen/qwen3-embedding-8b` whose providers are often blocked),
batched (≤ 64 inputs/request). Embed the 5 text aspects separately. L2-normalize
and store as f32 LE blobs in `embedding`. Re-embed when `content_hash` or model
changes.

Both HTTP clients take a `base_url` and are tested with `wiremock`. A
`FakeEmbedder` (deterministic hash → vector) and `FakeExtractor` exist behind
traits `Embedder` / `AspectExtractor` for tests and `--offline` dev runs.
Concurrency ≤ 4 requests, retry 429/5xx with backoff.

## 3. Training data

Label = `ln(worked_hours_split)` for issues that are **completed** and have
`worked_hours_split ≥ 0.25`. Worked hours of an issue include intervals on the
issue itself only (not children); a parent whose children carry the work is
simply not a label (its own intervals may be small). Non-mine issues are
allowed in the training set (they come from the backfill).

## 4. Features

- Per text aspect: PCA (fit on training embeddings, `k = min(8, n−1)`
  components; implement via `nalgebra` SVD or power iteration — no BLAS
  dependency) → 5×k dims.
- Numeric: `ln(1 + description chars)`, number of children, priority one-hot
  (5), Linear estimate (value, plus missing flag), `size_hint` ordinal 0..4,
  `uncertainty` ordinal 0..2, has due date, label count.

## 5. Models (trait `Regressor { fit, predict -> (mean_ln, p10_ln, p90_ln) }`)

| Method | Used when | Notes |
| --- | --- | --- |
| `prior` | `n < 10` | XS 0.5h, S 1.5h, M 4h, L 10h, XL 24h; p10 = ÷2.5, p90 = ×2.5 |
| `knn` | `n ≥ 10` | cosine similarity on the concatenation of the 5 normalized aspect embeddings; k = min(7, n); similarity-weighted mean of ln hours; p10/p90 = weighted quantiles of neighbours |
| `gbm` | `n ≥ 40` | gradient-boosted trees, pure Rust (`perpetual` crate preferred, else `gbdt`); p10/p90 from out-of-fold residual quantiles |

Model selection: 5-fold CV MAE on ln-hours; pick the best of the eligible
methods (ties → simpler). Persist in `model_artifact` (serde + bincode/JSON),
mark active, store `metrics_json` (`mae_ln`, `median_ape`, `n`, per method).
`estimate.hours = exp(mean_ln)`. If the issue has an explicit Linear estimate
and the model is `prior`, use `prior` scaled by the points mapping
(1→1h, 2→2h, 3→4h, 5→8h, 8→16h; other values interpolated geometrically
between anchors and clamped outside) instead.

## 6. App jobs

- Estimation runs as a background job (spec 12 §5) for new/changed issues
  after each Linear sync, when an OpenRouter key is configured. Its run
  summary (calls made vs cache hits, model metrics) is in Activity; the
  Estimation settings section shows cache stats and a **Dry run** button
  that reports how many calls a run would make.
- The expensive steps — the cross-validation, the fit and the prediction loop
  — run on the **blocking pool**, on data they own, never on an async worker
  (spec 08 §Async): a worker kept busy in sync code does not run the tasks
  queued behind it, starting with the task sqlx spawns to put a released
  connection back into the pool, and every page load then waits for the whole
  section ("Failed to acquire connection from pool: Connection pool timed
  out"). The database reads that stay in the async path are short queries.
- Each issue's estimate (hours, p10–p90, method) and, on demand, its aspects
  and nearest neighbours are shown in the issue details (Triage / Buckets).

## 7. Full historical backfill

**Import history** (Settings › Work reports) then **Train on history** (Settings › Estimation):
1. Work-report backfill on each machine (05 §4) and ingest.
2. Collect every ticket identifier appearing in confident markers; fetch the
   missing ones from Linear by identifier (`issue(id: "KFF-129")` accepts
   identifiers) even when not mine.
3. `estimate run` over all of them, train, report metrics.
