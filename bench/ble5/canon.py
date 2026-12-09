"""Rewrite tshark field output with numbers in decimal and booleans as 0/1,
so it can be compared with `ble5_corpus dump`. Reads stdin, writes stdout."""
import sys


def canon(v):
    def one(x):
        if x in ("True", "1"):
            return "1"
        if x in ("False", "0"):
            return "0"
        try:
            return str(int(x, 0))
        except ValueError:
            return x
    return ",".join(one(x) for x in v.split(",")) if v else ""


ADDRESS = (7, 8)
for line in sys.stdin:
    cols = line.rstrip("\n").split("\t")
    cols = [c if i in ADDRESS else canon(c) for i, c in enumerate(cols)]
    # TxAdd / RxAdd only mean something next to the address they describe.
    for flag, address in ((2, 7), (3, 8)):
        if not cols[address]:
            cols[flag] = ""
    # An absent CRC flag means the CRC was right.
    if cols[-1] == "":
        cols[-1] = "0"
    print("\t".join(cols))
