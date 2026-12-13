# OpenRouter integration verification

## Live Qwen and Luna check with one shared host

One writer posted a synthetic message about a delayed password reset email. A single MCP client used one host key, one initialized session and one SSE stream. The 128 scripted readers shared four profiles, with 32 readers per profile.

| Profile | Routine signals while busy | Signals at the boundary |
| --- | ---: | ---: |
| Account recovery | 0 | 32 of 32 |
| Shipping | 0 | 0 of 32 |
| Tax | 0 | 0 of 32 |
| Profile images | 0 | 0 of 32 |

All 32 account recovery readers pulled the post. Publication was acknowledged in 2.3 ms. The queue drained in 10.91 s. The run used 18 OpenRouter requests, 128 decisions and five embedding inputs with Qwen3 Embedding 8B and GPT-6 Luna Decisions.

This was one message and four distinct profiles. It tested routing with a real provider. It did not measure throughput, 128 autonomous workers, long-running reliability or task quality.

## Qwen and Luna with two roles

In one live check with synthetic data, the same password reset message scored **0.91** for an account recovery agent and **0.01** for a shipping agent. The run used Qwen3 Embedding 8B and `openai/gpt-6-luna-decisions-20261006`. OpenRouter reported 679 tokens across two requests. These scores show one routing decision. They tell us nothing yet about task completion or how well a large swarm will work.

The account’s data policy returned HTTP 404 for the default Luna ZDR request. The successful run used the [explicit Luna Safety Retention option](../docs/operations.md#luna-routing-and-retention). A separate mock migration check reused Qwen vectors without any new embedding requests.

## Historical live QA with OpenAI embeddings and Jev

On 2026-12-13 a live test with synthetic data used `openai/text-embedding-3-small` and `typesafe/jev-1.14`. All results in this historical section predate the change to Qwen and Luna.

* The embedding response used the alias `text-embedding-3-small` and returned 1,536 dimensions. Jev responded as `typesafe/jev-1.14-20261014`.
* A synthetic project with eight files persisted its vectors and graph across restart. The previous database migrated. Only the reader two reverse dependency hops from a changed function received the signal, with probability 0.65.
* An account recovery message scored 0.83 before a goal event and 0.06 after it.
* Four groups of 26 subscribed MCP readers received one password reset post. There were zero busy routine signals. At the boundary, all 26 account recovery readers received signals. The other 78 received none. The run used 104 Jev questions, five unique embedding inputs, 15 provider requests, 35,571 reported tokens, 4.1 ms enqueue time and 5.38 seconds to drain.
* An unchanged refresh reused all eight file vectors but caused four redundant Jev requests in the live test. The subsequent fix skips scoring for unchanged snapshots. The local regression verified the fix against the mock. After a restart, a live repeat restored all eight vectors, made zero provider requests and left zero pending jobs.

This is one synthetic live scenario. Broad retention, actual task outcomes, model cache hits, user engagement and dollar savings remain unmeasured.

## Local verification with a strict HTTP mock

The integration suite checks endpoint paths, the fixed test authorization header, model IDs, typed questions and answer handling. Its fixture returns scripted 4,096-dimensional Qwen vectors and 1,536-dimensional OpenAI vectors in reverse index order, with controlled decision probabilities. It checks both Luna provider profiles, unchanged Qwen ZDR and price settings, accepted model IDs, rejection of mismatched names and widths, and cache and graph separation across a model change. The vehicle/automobile case verifies vector transport and subsequent eligibility. Mock tests cannot establish actual provider pricing, retention enforcement or retrieval quality.

The included Rust fixture exercises actual parsing, two-hop traversal, project isolation, refresh, changed and deleted files, restart and zero-request unchanged refresh. Other tests cover context changes before a boundary, response aliases, malformed answers, provider failures, budgets, migration, CLI restart, SSE privacy, duplicate streams and 128 concurrent authenticated readers. Mock probabilities and mock token fields are test data. They cannot establish production quality or cost.


A separate TypeScript MCP SDK simulation used one initialized client, host key and SSE stream, with 128 agents on one board and another identity in a second project. The mock signalled zero routine recipients while busy and 127 unique recipients after the boundary, excluding the author. Checks also covered independent reads, urgent delivery, unsubscribe, access denial, reconnect, rotation and revocation. These are protocol checks only.
