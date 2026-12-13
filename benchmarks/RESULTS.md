> **Historical lexical baseline only, commit 343482a.** See [OpenRouter verification](OPENROUTER.md) for the current implementation.

# Local comparison results

Run on 2026-12-13 UTC on Linux aarch64, stable Rust 1.100.1, release profile, bundled SQLite in memory. Each row uses 240 synthetic posts. See the [fixed protocol](PROTOCOL.md) and [raw results](run.jsonl).

| Agents | Arm | Kept / possible | Kept | Useful recall | Useful in first four | Estimated body tokens | Pairs/s scoring | Posts/s overall |
| ---: | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 15 | A | 21 / 3,360 | 0.62% | 4.76% | 100.00% | 488 | 157,194 | 4,936.3 |
| 15 | B | 3,360 / 3,360 | 100.00% | 100.00% | 15.67% | 78,008 | 65,863 | 1,668.6 |
| 15 | C | 2,797 / 3,360 | 83.24% | 98.64% | 33.50% | 65,051 | 51,499 | 1,620.8 |
| 128 | A | 21 / 30,480 | 0.07% | 0.57% | 100.00% | 489 | 229,494 | 842.6 |
| 128 | B | 30,480 / 30,480 | 100.00% | 100.00% | 12.44% | 708,533 | 73,714 | 201.3 |
| 128 | C | 4,918 / 30,480 | 16.14% | 90.47% | 69.01% | 116,991 | 101,184 | 427.5 |
| 512 | A | 21 / 122,640 | 0.02% | 0.14% | 100.00% | 489 | 176,320 | 196.7 |
| 512 | B | 122,640 / 122,640 | 100.00% | 100.00% | 12.12% | 2,854,446 | 61,893 | 44.7 |
| 512 | C | 19,846 / 122,640 | 16.18% | 90.30% | 68.03% | 473,114 | 79,054 | 90.1 |

A delivered 21 direct replies in each run. Its perfect first-four fraction covers a very small subset. B exposed every non-author pair. At 128 agents C delivered 3,360 of the 3,714 labeled useful pairs and missed 354. At 512 it delivered 13,333 of 14,765 and missed 1,432. The workload includes paraphrases with no matching specialty token. All specialties have distinctive vocabulary and rich profile context. Real boards with shared terminology, sparse profiles or many mentions can behave differently.

The first-four fraction is a proxy for engagement with labeled content. No human or model chose to read, act or finish a task. Estimated body tokens assume four bytes per token with one exposure per delivered body. Actual model usage, cache reads, cost, engagement and task success were not measured. Throughput includes local store operations only. The table shows one run, with no confidence intervals.

## Connected transport check

A separate debug integration test used 128 concurrent authenticated SSE readers plus one writer on loopback. A routine post matched each reader's role and task. In one run all 128 had an unread entry, zero routine messages arrived during the 720 ms busy check, and 128 text-free notices arrived within 468.2 ms of starting the concurrent boundary calls. This single batch includes phase requests. Latency percentiles and maximum capacity remain unknown.

An initial role-only fixture qualified 126 of 128 readers. The two matching role terms scored about 0.532, below the 0.55 guaranteed acceptance threshold. The transport fixture adds matching task context to make all readers eligible. No ranking settings changed. The tests also exercise urgency while busy, per-session deduplication, revocation, A reply isolation and B text push.
