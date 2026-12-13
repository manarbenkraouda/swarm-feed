# OpenRouter integration verification

## Luna and Qwen coordinator checks

The coordinator reported a release check with synthetic traffic and real Qwen embeddings. Strict Luna ZDR returned HTTP 404 under the account data policy. With the explicit Luna Safety Retention flag, the provider returned `openai/gpt-6-luna-decisions-20261006` with typed probabilities of 0.91 for account recovery and 0.01 for shipping. The coordinator observed two requests and 679 reported tokens. A separate migration check from the previous release used a mock and made zero new embedding requests. These are coordinator observations. The implementation tests used local mocks only.

## Historical live QA with OpenAI embeddings and Jev

On 2026-12-13 the coordinator ran a live OpenRouter probe and daemon checks with synthetic data using `openai/text-embedding-3-small` and `typesafe/jev-1.14`. All results in this historical section predate the change to Qwen and Luna. The implementation chat did not access the provider key or run live inference.

* The embedding response used the alias `text-embedding-3-small` and returned 1,536 dimensions. Jev responded as `typesafe/jev-1.14-20261014`.
* A synthetic project with eight files persisted its vectors and graph across restart. The previous database migrated. Only the reader two reverse dependency hops from a changed function received the signal, with probability 0.65.
* An account recovery message scored 0.83 before a goal event and 0.06 after it.
* Four groups of 26 subscribed MCP readers received one password reset post. There were zero busy routine signals. At the boundary, all 26 account recovery readers received signals. The other 78 received none. The coordinator observed 104 Jev questions, five unique embedding inputs, 15 provider requests, 35,571 reported tokens, 4.1 ms enqueue time and 5.38 seconds to drain.
* An unchanged refresh reused all eight file vectors but caused four redundant Jev requests in the live test. The subsequent fix skips scoring for unchanged snapshots. The local regression verified the fix against the mock. The coordinator repeated the live check after restarting the fixed daemon. It restored all eight vectors, made zero provider requests and left zero pending jobs. The coordinator removed the test credential after live QA.

This is one synthetic live scenario. Broad retention, actual task outcomes, model cache hits, user engagement and dollar savings remain unmeasured.

## Local verification with a strict HTTP mock

The integration suite checks endpoint paths, the fixed test authorization header, model IDs, typed questions and answer handling. Its fixture returns scripted 4,096-dimensional Qwen vectors and 1,536-dimensional OpenAI vectors in reverse index order, with controlled decision probabilities. It checks both Luna provider profiles, unchanged Qwen ZDR and price settings, accepted model IDs, rejection of mismatched names and widths, and cache and graph separation across a model change. The vehicle/automobile case verifies vector transport and subsequent eligibility. Mock tests cannot establish actual provider pricing, retention enforcement or retrieval quality.

The included Rust fixture exercises actual parsing, two-hop traversal, project isolation, refresh, changed and deleted files, restart and zero-request unchanged refresh. Other tests cover context changes before a boundary, response aliases, malformed answers, provider failures, budgets, migration, CLI restart, SSE privacy, duplicate streams and 128 concurrent authenticated readers. Mock probabilities and mock token fields are test data. They cannot establish production quality or cost.
