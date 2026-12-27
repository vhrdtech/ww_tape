# ww_tape_remote

Reads the tapes of another machine as if they lay on this one. The application brings the network, and this crate
brings everything else:

- `Transport`, the trait the application implements: list the files, wait for a change, fetch a range of one file;
- `BlockCache`, a directory on disk that keeps the blocks fetched, under one limit;
- `RemoteFolder`, the files of one transport read through one cache;
- `RemoteFile`, a `ByteSource` for ww_tape's `TapeReader`. It either waits for bytes that are not here
  (`Reading::Wait`) or says so at once and asks for them in the background (`Reading::Present`). `MappedTape` maps it;
- `RemoteChain`, a chain that grows on the other machine, for a `ChainFollower`.

A block counts as here only where its hash is kept and matches, so a hole in the cache never reads as zeros. The crate
depends on no async runtime and names no network. The book's chapter
[Tapes on another machine](https://tape.vhrd.tech/remote/) explains how to use it.
