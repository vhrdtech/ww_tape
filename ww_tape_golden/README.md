# ww_tape_golden

Tests only: the golden files of `ww_tape` and `ww_tape_summary`. A golden file pins the bytes a fixed input writes,
and its name starts with the format version it was written in (`v2-index.hex`). `check` compares a test's text with
the golden; `WW_TAPE_GOLDEN=update` (`just tape-golden-update`) writes it first.

The update refuses to change a golden that the latest release tag (`v*`) holds with other bytes. Such a change is a
format change: raise `ww_tape::VERSION`, and the update writes goldens of the new version. The goldens of older
versions stay as fixtures, which a test reads and expects refused.

A compatible change of a definition raises the revision of `ww_tape::WIRE` instead. The update writes the goldens it
changed under the wire line (`v2-w2.1-index.hex`), and a test expects the older ones to read.

Where the writer puts copies and how large its blocks are is its choice within the format, so no format change. A
released golden such a choice moves stays, and a test reads it whole. The new bytes get a golden of another name.
