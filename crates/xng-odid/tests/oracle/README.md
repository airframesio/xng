# Reference corpus

`gen_corpus.c` asks opendroneid-core-c (the Open Drone ID reference
implementation, Apache-2.0) to encode and decode about 800 cases and writes
what it decoded, one JSON object per line. `../reference_corpus.rs` decodes
the same bytes with xng-odid and compares every field.

`corpus.jsonl` is not in the repository yet. To generate it:

```sh
git clone https://github.com/opendroneid/opendroneid-core-c
cc -O1 -I opendroneid-core-c/libopendroneid -o gen_corpus gen_corpus.c \
   opendroneid-core-c/libopendroneid/opendroneid.c \
   opendroneid-core-c/libopendroneid/wifi.c -lm
./gen_corpus > corpus.jsonl
cargo test -p xng-odid --test reference_corpus
```

The generator is deterministic (fixed seed), so the file is reproducible.
Without the file the test prints that it was skipped and passes.
