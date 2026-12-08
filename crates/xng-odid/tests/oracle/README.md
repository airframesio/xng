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

On macOS the library's `wifi.c` includes `<byteswap.h>`, which does not
exist there. Put a shim header outside both repositories and add its
directory with one more `-I`:

```c
#define bswap_16 __builtin_bswap16
#define bswap_32 __builtin_bswap32
#define bswap_64 __builtin_bswap64
```

The generator is deterministic (fixed seed), so the file is reproducible.
Last generated 2026-12-08 against opendroneid-core-c `9af94af`: 760 cases,
SHA-256 `a04d5844ff998f027ec37fd396fa86beee89fb9263c2c8ca7b6710cffe0b8ee7`,
no differences. The durable copy belongs in `airframesio/xng-corpus` at
`drone/odid/corpus.jsonl`; the test reads it from there when `XNG_CORPUS`
is set.
Without the file the test prints that it was skipped and passes.
