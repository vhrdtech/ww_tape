---
level: advanced
---

# Advanced

The Advanced part covers the options behind the defaults of the Basic part, and when to pick each one. Read it when a
default is not enough. A device may run several clocks across reboots, a producer may encode its own chunks, or a
viewer may follow a recording while it grows.

The part assumes the Basic part: tracks, blocks, a [[writer]] and its files, and a [[reader]]. Its chapters stand more
on their own than the Basic ones, so you can read the one you need. Every page in this part has the Advanced badge.

## Chapters

| Chapter | What it teaches |
|---|---|
| [Time](../clocks.md) | Clocks with exact rates, clock maps between them, and boots and epochs. |
| [Writing in depth](../own_chunks.md) | A producer's own chunks, the codecs of event times and samples, and live feeds and relays. |
| [Reading in depth](../growing_pieces.md) | A piece that grows while it is read, fields and images on grid tracks, and tapes on another machine. |
| [Copies and media](../copies.md) | Checks and range hashes for copies, checking many pieces at once, and raw cards with their gaps and duplicates. |

When a chapter leaves a question about the bytes or the reasons behind them, the [Nomicon](../nomicon/index.md)
answers it.
