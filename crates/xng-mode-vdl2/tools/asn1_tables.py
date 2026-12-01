#!/usr/bin/env python3
"""Compile the ATN ASN.1 modules in docs/asn1/ into the PER tables that
crates/xng-mode-vdl2/src/asn1per.rs reads (data/atn_asn1.json).

    python3 crates/xng-mode-vdl2/tools/asn1_tables.py > crates/xng-mode-vdl2/data/atn_asn1.json

Only the subset of X.680 the ICAO modules use is understood: type and value
assignments, SEQUENCE/SET (OPTIONAL, DEFAULT, extension markers), CHOICE,
SEQUENCE/SET OF, INTEGER, ENUMERATED, BOOLEAN, NULL, BIT/OCTET STRING,
OBJECT IDENTIFIER, RELATIVE-OID, the character string types, open types
(ANY, CLASS.&Type) and tags. Constraints are reduced to their PER-visible
parts (X.691 clause 9): value ranges, SIZE and permitted alphabets.

Table format (see asn1per.rs): one entry per type with
  n     type name (built-in name for anonymous simple types)
  k     SEQUENCE, CHOICE, SEQUENCE_OF, INT, ENUM, BOOL, NULL, STR, BITS,
        OCTETS, OID, RELOID or ANY
  pc    {"v": value constraint, "s": size constraint, "c2v": alphabet}
        where a constraint is [flags, range bits, effective bits, lb, ub]
        (flags: 1 semi-constrained, 2 constrained, 4 extensible)
  el    members {"n", "t", "o": optional/default, "x": extension addition,
        "dv": default}
  ext   SEQUENCE/CHOICE/ENUM: 1 when extensible
  roms  SEQUENCE: number of optional root members
  canon CHOICE: textual index of each root alternative in canonical tag order
  enum  ENUM: [value, name] pairs, root items by value then additions
"""

import json
import re
import sys
from pathlib import Path

MODULES = ["atn-ulcs.asn", "atn-cpdlc.asn", "atn-cm.asn", "atn-adsc.asn"]

ROOTS = [
    "ACSE-apdu", "Fully-encoded-data",
    "ProtectedAircraftPDUs", "ProtectedGroundPDUs",
    "ATCUplinkMessage", "ATCDownlinkMessage",
    "CMAircraftMessage", "CMGroundMessage",
    "ADSAircraftPDUs", "ADSGroundPDUs",
    "ADSReport", "ADSAccept", "ADSReject", "ADSNonCompliance",
    "ADSPositiveAcknowledgement", "ADSRequestContract",
]

# Universal tags, for the canonical order of CHOICE alternatives (X.680 8.6).
UNIVERSAL = {
    "BOOL": 1, "INT": 2, "BITS": 3, "OCTETS": 4, "NULL": 5, "OID": 6,
    "ObjectDescriptor": 7, "EXTERNAL": 8, "ENUM": 10, "RELOID": 13,
    "SEQUENCE": 16, "SEQUENCE_OF": 16, "SET": 17,
    "NumericString": 18, "PrintableString": 19, "IA5String": 22,
    "GraphicString": 25, "VisibleString": 26, "GeneralString": 27,
}
CLASS_ORDER = {"UNIVERSAL": 0, "APPLICATION": 1, "CONTEXT": 2, "PRIVATE": 3}

PRINTABLE = sorted(set(
    [ord(c) for c in "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789 '()+,-./:=?"]
))
ALPHABETS = {
    "IA5String": list(range(0, 128)),
    "VisibleString": list(range(32, 127)),
    "PrintableString": PRINTABLE,
    "NumericString": [ord(c) for c in " 0123456789"],
}
KNOWN_MULTIPLIER = set(ALPHABETS)
OTHER_STRINGS = {"GraphicString", "GeneralString", "ObjectDescriptor", "UTF8String",
                 "TeletexString", "T61String", "VideotexString", "UniversalString",
                 "BMPString"}


# ---------------------------------------------------------------- lexer

TOKEN = re.compile(r"""
    (?P<ws>\s+)
  | (?P<str>"(?:[^"]|"")*")
  | (?P<op>::=|\.\.\.|\.\.|\[\[|\]\]|[{}()\[\],;|.@<>^!:])
  | (?P<num>-?\d+)
  | (?P<id>&?[A-Za-z][A-Za-z0-9-]*)
""", re.X)


def strip_comments(text):
    out = []
    for line in text.splitlines():
        # "--" starts a comment that ends at the next "--" or the line end.
        res, i, in_str = [], 0, False
        while i < len(line):
            if line[i] == '"':
                in_str = not in_str
            if not in_str and line.startswith("--", i):
                j = line.find("--", i + 2)
                if j < 0:
                    break
                i = j + 2
                continue
            res.append(line[i])
            i += 1
        out.append("".join(res))
    return re.sub(r"/\*.*?\*/", " ", "\n".join(out), flags=re.S)


def tokenize(text):
    toks, pos = [], 0
    text = strip_comments(text)
    while pos < len(text):
        m = TOKEN.match(text, pos)
        if not m:
            raise SyntaxError(f"bad character {text[pos]!r} near {text[pos:pos + 40]!r}")
        pos = m.end()
        if m.lastgroup != "ws":
            toks.append(m.group())
    return toks


# ---------------------------------------------------------------- parser

class Parser:
    def __init__(self, toks):
        self.t = toks
        self.i = 0

    def peek(self, k=0):
        return self.t[self.i + k] if self.i + k < len(self.t) else None

    def next(self):
        tok = self.t[self.i]
        self.i += 1
        return tok

    def accept(self, tok):
        if self.peek() == tok:
            self.i += 1
            return True
        return False

    def expect(self, tok):
        got = self.next()
        if got != tok:
            ctx = " ".join(self.t[max(0, self.i - 8):self.i + 4])
            raise SyntaxError(f"expected {tok!r}, got {got!r} near: {ctx}")
        return got

    def skip_braces(self):
        """Skip a balanced {...} (or (...)) group starting at the cursor."""
        open_tok = self.next()
        close = {"{": "}", "(": ")"}[open_tok]
        depth = 1
        while depth:
            tok = self.next()
            if tok == open_tok:
                depth += 1
            elif tok == close:
                depth -= 1

    # -- modules

    def modules(self):
        mods = []
        while self.peek() is not None:
            name = self.next()
            if self.peek() == "{":
                self.skip_braces()
            self.expect("DEFINITIONS")
            tagging = "EXPLICIT"
            while self.peek() != "::=":
                tok = self.next()
                if tok in ("AUTOMATIC", "IMPLICIT", "EXPLICIT"):
                    tagging = tok
            self.expect("::=")
            self.expect("BEGIN")
            mods.append({"name": name, "tagging": tagging, "assign": self.body()})
        return mods

    def body(self):
        assigns = []
        while self.peek() != "END":
            if self.peek() == "EXPORTS":
                while self.next() != ";":
                    pass
                continue
            if self.accept("IMPORTS"):
                syms = []
                while not self.accept(";"):
                    tok = self.next()
                    if tok == "FROM":
                        mod = self.next()
                        if self.peek() == "{":
                            self.skip_braces()
                        assigns.append(("import", mod, syms))
                        syms = []
                    elif tok != ",":
                        syms.append(tok)
                continue
            assigns.append(self.assignment())
        self.expect("END")
        return assigns

    def assignment(self):
        name = self.next()
        if self.peek() == "::=":
            self.next()
            if self.peek() in ("CLASS", "TYPE-IDENTIFIER"):
                # Information object class: not a type.
                if self.next() == "CLASS":
                    self.skip_braces()
                    if self.peek() == "WITH":
                        self.next(), self.next()
                        self.skip_braces()
                return ("class", name, None)
            return ("type", name, self.type_())
        # Value or object set assignment: "name Type ::= value".
        while self.peek() != "::=":
            self.next()  # the governing type or class
        self.expect("::=")
        if self.peek() == "{":
            self.skip_braces()
            return ("value", name, None)
        value = self.next()
        return ("value", name, int(value) if re.fullmatch(r"-?\d+", value) else value)

    # -- types

    def tag(self):
        self.expect("[")
        cls = "CONTEXT"
        if self.peek() in ("UNIVERSAL", "APPLICATION", "PRIVATE"):
            cls = self.next()
        num = int(self.next())
        self.expect("]")
        mode = None
        if self.peek() in ("IMPLICIT", "EXPLICIT"):
            mode = self.next()
        return (cls, num)

    def type_(self):
        tag = None
        if self.peek() == "[":
            tag = self.tag()
        node = self.builtin()
        if tag:
            node["tag"] = tag
        while self.peek() == "(":
            self.constraint_into(node)
        return node

    def builtin(self):
        tok = self.next()
        if tok in ("SEQUENCE", "SET"):
            if self.peek() == "{":
                return self.components(tok)
            size = None
            if self.peek() == "(":
                self.next()
                self.expect("SIZE")
                size = self.constraint_spec()
                self.expect(")")
            elif self.peek() == "SIZE":
                self.next()
                size = self.constraint_spec()
            self.expect("OF")
            if re.fullmatch(r"[a-z][A-Za-z0-9-]*", self.peek()) and self.peek(1) not in (",", "}"):
                self.next()  # SEQUENCE OF identifier Type
            return {"k": "SEQUENCE_OF", "el": self.type_(), "size": size,
                    "u": "SET" if tok == "SET" else "SEQUENCE"}
        if tok == "CHOICE":
            return self.alternatives()
        if tok == "INTEGER":
            if self.peek() == "{":
                self.skip_braces()
            return {"k": "INT"}
        if tok == "ENUMERATED":
            return self.enumerated()
        if tok == "BOOLEAN":
            return {"k": "BOOL"}
        if tok == "NULL":
            return {"k": "NULL"}
        if tok == "BIT":
            self.expect("STRING")
            if self.peek() == "{":
                self.skip_braces()
            return {"k": "BITS"}
        if tok == "OCTET":
            self.expect("STRING")
            return {"k": "OCTETS"}
        if tok == "OBJECT":
            self.expect("IDENTIFIER")
            return {"k": "OID"}
        if tok == "RELATIVE-OID":
            return {"k": "RELOID"}
        if tok == "ANY":
            if self.peek() == "DEFINED":
                self.next(), self.next(), self.next()
            return {"k": "ANY"}
        if tok == "EXTERNAL":
            return {"k": "REF", "ref": "EXTERNALt"}
        if tok in KNOWN_MULTIPLIER:
            return {"k": "STR", "u": tok}
        if tok in OTHER_STRINGS:
            return {"k": "STR", "u": tok}
        if self.peek() == "." and self.peek(1, ) and self.peek(1).startswith("&"):
            self.next()
            field = self.next()
            if self.peek() == "(":
                self.skip_braces()  # table constraint
            return {"k": "ANY"} if field[1:2].isupper() else {"k": "OID"}
        return {"k": "REF", "ref": tok}

    def components(self, kind):
        self.expect("{")
        members, ext_seen, markers = [], False, 0
        while not self.accept("}"):
            if self.accept("..."):
                markers += 1
                if self.peek() == "!":
                    self.next(), self.next()
            elif self.accept("[["):
                raise SyntaxError("extension addition groups are not supported")
            else:
                name = self.next()
                t = self.type_()
                m = {"n": name, "t": t, "o": False, "x": markers == 1}
                if self.accept("OPTIONAL"):
                    m["o"] = True
                elif self.accept("DEFAULT"):
                    m["o"] = True
                    m["dv"] = self.value()
                members.append(m)
            self.accept(",")
        return {"k": "SEQUENCE", "u": kind, "el": members, "ext": markers > 0}

    def value(self):
        if self.peek() == "{":
            self.skip_braces()
            return None
        tok = self.next()
        if re.fullmatch(r"-?\d+", tok):
            return int(tok)
        return tok

    def alternatives(self):
        self.expect("{")
        alts, markers = [], 0
        while not self.accept("}"):
            if self.accept("..."):
                markers += 1
                if self.peek() == "!":
                    self.next(), self.next()
            else:
                name = self.next()
                alts.append({"n": name, "t": self.type_(), "x": markers == 1})
            self.accept(",")
        return {"k": "CHOICE", "el": alts, "ext": markers > 0}

    def enumerated(self):
        self.expect("{")
        items, markers = [], 0
        while not self.accept("}"):
            if self.accept("..."):
                markers += 1
                if self.peek() == "!":
                    self.next(), self.next()
            else:
                name = self.next()
                val = None
                if self.accept("("):
                    val = int(self.next())
                    self.expect(")")
                items.append([name, val, markers == 1])
            self.accept(",")
        return {"k": "ENUM", "items": items, "ext": markers > 0}

    # -- constraints

    def constraint_into(self, node):
        self.expect("(")
        if self.peek() in ("CONSTRAINED", "WITH") or self.peek() == "{":
            # User-defined, inner-subtype or table constraint: not PER-visible.
            depth = 1
            while depth:
                tok = self.next()
                depth += tok == "("
                depth -= tok == ")"
            return
        spec = self.constraint_spec_inner()
        self.expect(")")
        node.setdefault("cons", []).append(spec)

    def constraint_spec(self):
        self.expect("(")
        spec = self.constraint_spec_inner()
        self.expect(")")
        return spec

    def constraint_spec_inner(self):
        """Root and extension element sets: {"root": [...], "ext": bool}.
        Elements: ("range", lo, hi), ("size", spec), ("from", spec)."""
        root, ext, part = [], False, "root"
        while self.peek() not in (")",):
            if self.accept("..."):
                ext, part = True, "ext"
                continue
            if self.accept(",") or self.accept("|") or self.accept("UNION"):
                continue
            el = self.element()
            if part == "root":
                root.append(el)
        return {"root": root, "ext": ext}

    def element(self):
        tok = self.peek()
        if tok == "SIZE":
            self.next()
            return ("size", self.constraint_spec())
        if tok == "FROM":
            self.next()
            return ("from", self.constraint_spec())
        if tok == "(":
            return ("nested", self.constraint_spec())
        lo = self.bound()
        if self.accept(".."):
            return ("range", lo, self.bound())
        return ("range", lo, lo)

    def bound(self):
        tok = self.next()
        if self.peek() == "<":  # lo<..
            self.next()
        if re.fullmatch(r"-?\d+", tok):
            return int(tok)
        if tok in ("MIN", "MAX"):
            return tok
        if tok.startswith('"'):
            return tok[1:-1]
        return ("valueref", tok)


# ---------------------------------------------------------------- compiler

def bits_for(r):
    return 0 if r <= 0 else r.bit_length()


class Compiler:
    def __init__(self, modules):
        # Names are scoped by module: a reference resolves in its own module,
        # then through that module's IMPORTS. Each definition gets a key
        # "Module.Name" and each REF node is rewritten to that key.
        self.defs, self.values, self.tagging = {}, {}, {}
        scopes = {}
        for mod in modules:
            local, imports = {}, {}
            for kind, name, node in mod["assign"]:
                if kind == "type":
                    local[name] = f"{mod['name']}.{name}"
                    self.defs[local[name]] = node
                    self.tagging[local[name]] = mod["tagging"]
                elif kind == "value" and node is not None:
                    self.values[name] = node
                elif kind == "import":
                    for sym in node:
                        imports[sym] = name
            scopes[mod["name"]] = (local, imports)

        def lookup(modname, ref):
            local, imports = scopes[modname]
            if ref in local:
                return local[ref]
            if ref in imports:
                return lookup(imports[ref], ref)
            hits = [m for m, (l, _) in scopes.items() if ref in l]
            if len(hits) == 1:
                return scopes[hits[0]][0][ref]
            raise KeyError(f"{ref} is not defined in {modname}")

        def rewrite(node, modname):
            if isinstance(node, dict):
                if node.get("k") == "REF":
                    node["ref"] = lookup(modname, node["ref"])
                for v in node.values():
                    rewrite(v, modname)
            elif isinstance(node, list):
                for v in node:
                    rewrite(v, modname)

        for mod in modules:
            for kind, name, node in mod["assign"]:
                if kind == "type":
                    rewrite(node, mod["name"])
        self.scopes, self.lookup = scopes, lookup
        self.types, self.index = [], {}

    @staticmethod
    def canon_form(node):
        return json.dumps(node, sort_keys=True)

    # -- constraint evaluation

    def val(self, b):
        if isinstance(b, tuple) and b[0] == "valueref":
            return self.values[b[1]]
        return b

    def ranges(self, spec):
        """Effective value range of a constraint spec (X.691 9.3.18)."""
        lo, hi = None, None
        for el in spec["root"]:
            if el[0] == "range":
                a, b = self.val(el[1]), self.val(el[2])
                a = None if a == "MIN" else a
                b = None if b == "MAX" else b
            elif el[0] == "nested":
                r = self.ranges(el[1])
                if r is None:
                    continue
                a, b, _ = r
            else:
                continue
            lo = a if lo is None and a is not None else (min(lo, a) if a is not None and lo is not None else lo)
            hi = b if hi is None and b is not None else (max(hi, b) if b is not None and hi is not None else hi)
            if a is None:
                lo = "MIN"
            if b is None:
                hi = "MAX"
        if lo is None and hi is None:
            return None
        return (None if lo == "MIN" else lo, None if hi == "MAX" else hi, spec["ext"])

    def size_of(self, cons_list):
        for spec in cons_list or []:
            for el in spec["root"]:
                if el[0] == "size":
                    return self.ranges(el[1])
        return None

    def value_of(self, cons_list):
        out = None
        for spec in cons_list or []:
            r = self.ranges(spec)
            if r is not None:
                out = r
        return out

    def alphabet_of(self, cons_list, base):
        chars = None
        for spec in cons_list or []:
            for el in spec["root"]:
                if el[0] == "from":
                    s = set()
                    for e in el[1]["root"]:
                        a, b = e[1], e[2]
                        if isinstance(a, str) and isinstance(b, str) and len(a) == 1 and len(b) == 1:
                            s.update(range(ord(a), ord(b) + 1))
                        elif isinstance(a, str):
                            s.update(ord(c) for c in a)
                    chars = sorted(s) if chars is None else sorted(set(chars) & s)
        return chars if chars is not None else base

    @staticmethod
    def pc_range(r, size=False):
        """[flags, range bits, effective bits, lb, ub] for a value or size range."""
        if r is None:
            return [0, -1, -1, 0, 0]
        lo, hi, ext = r
        flags = 4 if ext else 0
        if lo is not None and hi is not None and not (size and hi >= 65536):
            b = bits_for(hi - lo)
            return [flags | 2, b, b, lo, hi]
        if lo is not None:
            # Semi-constrained: lengths are sent as they are.
            return [flags | 1, -1, -1, lo if not size else 0, 0]
        return [flags, -1, -1, 0, 0]

    # -- emission

    def resolve(self, node, cons=None):
        """Follow type references, collecting constraints on the way."""
        cons = list(cons or [])
        seen = set()
        while node["k"] == "REF":
            if node["ref"] in seen:
                raise ValueError(f"reference loop at {node['ref']}")
            seen.add(node["ref"])
            cons = list(node.get("cons", [])) + cons
            node = self.defs[node["ref"]]
        return node, list(node.get("cons", [])) + cons

    def tag_of(self, node, own_tag=None):
        if own_tag:
            return (CLASS_ORDER[own_tag[0]], own_tag[1])
        while node["k"] == "REF":
            if node.get("tag"):
                return (CLASS_ORDER[node["tag"][0]], node["tag"][1])
            node = self.defs[node["ref"]]
        if node.get("tag"):
            return (CLASS_ORDER[node["tag"][0]], node["tag"][1])
        if node["k"] == "CHOICE":
            tags = [self.tag_of(a["t"], a["t"].get("tag")) for a in node["el"] if not a["x"]]
            return min(tags)
        if node["k"] == "ANY":
            return (-1, 0)
        if node["k"] == "STR":
            return (0, UNIVERSAL.get(node["u"], 25))
        if node["k"] in ("SEQUENCE", "SEQUENCE_OF"):
            return (0, UNIVERSAL[node.get("u", "SEQUENCE")])
        return (0, UNIVERSAL[node["k"]])

    def emit(self, node, name=None, member=None, module_auto=False):
        """Index of the table entry for a type node."""
        if node["k"] == "REF" and not node.get("cons"):
            return self.named(node["ref"])
        if node["k"] == "REF":
            target, cons = self.resolve(node)
            return self.build(target, cons, name or node["ref"], self.tagging.get(node["ref"]) == "AUTOMATIC")
        return self.build(node, node.get("cons", []), name or self.builtin_name(node, member), module_auto)

    def named(self, name):
        if name in self.index:
            return self.index[name]
        node = self.defs[name]
        if node["k"] == "REF":
            target, cons = self.resolve(node)
            auto = self.tagging.get(name) == "AUTOMATIC"
            return self.build(target, cons, name, auto, register=name)
        return self.build(node, node.get("cons", []), name, self.tagging.get(name) == "AUTOMATIC",
                          register=name)

    @staticmethod
    def builtin_name(node, member):
        k = node["k"]
        simple = {"INT": "INTEGER", "BOOL": "BOOLEAN", "NULL": "NULL", "BITS": "BIT STRING",
                  "OCTETS": "OCTET STRING", "OID": "OBJECT IDENTIFIER",
                  "RELOID": "RELATIVE-OID", "ANY": "ANY"}
        if k in simple and not node.get("cons"):
            return simple[k]
        if k == "STR" and not node.get("cons"):
            return node["u"]
        return member or simple.get(k, k)

    def build(self, node, cons, name, auto, register=None):
        key = None
        if register is None:
            key = json.dumps([name, node, cons], sort_keys=True, default=str)
            if key in self.index:
                return self.index[key]
        idx = len(self.types)
        entry = {"n": name.split(".")[-1]}
        self.types.append(entry)
        self.index[register or key] = idx
        k = node["k"]
        entry["k"] = k
        if k == "SEQUENCE":
            entry["el"] = []
            for m in node["el"]:
                el = {"n": m["n"], "t": self.emit(m["t"], member=m["n"], module_auto=auto)}
                if m["o"]:
                    el["o"] = 1
                if m["x"]:
                    el["x"] = 1
                if "dv" in m and m["dv"] is not None:
                    dv = self.default(m["t"], m["dv"])
                    if dv is not None:
                        el["dv"] = dv
                entry["el"].append(el)
            entry["ext"] = int(node["ext"])
            entry["roms"] = sum(1 for m in node["el"] if m["o"] and not m["x"])
        elif k == "CHOICE":
            entry["el"] = []
            for a in node["el"]:
                el = {"n": a["n"], "t": self.emit(a["t"], member=a["n"], module_auto=auto)}
                if a["x"]:
                    el["x"] = 1
                entry["el"].append(el)
            roots = [i for i, a in enumerate(node["el"]) if not a["x"]]
            n = len(roots)
            entry["pc"] = {"v": [(4 if node["ext"] else 0) | 2, bits_for(n - 1), bits_for(n - 1), 0, n - 1],
                           "s": [0, -1, -1, 0, 0]}
            entry["ext"] = int(node["ext"])
            any_tag = any(node["el"][i]["t"].get("tag") for i in roots)
            if not (auto and not any_tag):
                order = sorted(roots, key=lambda i: self.tag_of(node["el"][i]["t"], node["el"][i]["t"].get("tag")))
                if order != roots:
                    entry["canon"] = order
        elif k == "SEQUENCE_OF":
            entry["el"] = [{"n": "", "t": self.emit(node["el"], module_auto=auto)}]
            size = node.get("size")
            r = self.ranges(size) if size else self.size_of(cons)
            if r is not None:
                entry["pc"] = {"v": [0, -1, -1, 0, 0], "s": self.pc_range(r, size=True)}
        elif k == "INT":
            r = self.value_of(cons)
            if r is not None:
                entry["pc"] = {"v": self.pc_range(r), "s": [0, -1, -1, 0, 0]}
        elif k == "ENUM":
            items = node["items"]
            used = {v for _, v, _ in items if v is not None}
            nxt = 0
            vals = []
            for nm, v, x in items:
                if v is None:
                    while nxt in used:
                        nxt += 1
                    v = nxt
                    used.add(v)
                vals.append((nm, v, x))
            root = sorted([(v, nm) for nm, v, x in vals if not x])
            adds = [(v, nm) for nm, v, x in vals if x]
            entry["enum"] = [[v, nm] for v, nm in root + adds]
            n = len(root)
            entry["pc"] = {"v": [(4 if node["ext"] else 0) | 2, bits_for(n - 1), bits_for(n - 1), 0, n - 1],
                           "s": [0, -1, -1, 0, 0]}
            entry["ext"] = int(node["ext"])
            entry["roots"] = n
        elif k in ("BITS", "OCTETS"):
            r = self.size_of(cons)
            if r is not None:
                v = [0, -1, -1, 0, 0] if k == "BITS" else [2, 8, 8, 0, 255]
                entry["pc"] = {"v": v, "s": self.pc_range(r, size=True)}
        elif k == "STR":
            base = ALPHABETS.get(node["u"])
            size = self.size_of(cons)
            if base is None:
                # Not a known-multiplier string: octets with a length.
                if size is not None:
                    entry["pc"] = {"v": [2, 8, 8, 0, 255], "s": self.pc_range(size, size=True)}
            else:
                chars = self.alphabet_of(cons, base)
                b = bits_for(len(chars) - 1)
                pc = {"v": [2, b, b, chars[0], chars[-1]], "s": self.pc_range(size, size=True)}
                if chars[-1] > (1 << b) - 1:
                    pc["c2v"] = chars
                entry["pc"] = pc
        return idx

    def default(self, tnode, dv):
        target, _ = self.resolve(tnode)
        if target["k"] == "ENUM" and isinstance(dv, str):
            for nm, v, _ in target["items"]:
                if nm == dv:
                    return v
            return None
        if target["k"] == "BOOL":
            return {"TRUE": 1, "FALSE": 0}.get(dv)
        if isinstance(dv, int):
            return dv
        return None


def main():
    here = Path(__file__).resolve().parents[3] / "docs" / "asn1"
    mods = []
    for f in MODULES:
        mods += Parser(tokenize((here / f).read_text(encoding="latin-1"))).modules()
    c = Compiler(mods)
    roots = {r: c.named(c.lookup(next(m for m in c.scopes if r in c.scopes[m][0]), r))
             for r in ROOTS}
    out = {
        "source": "Compiled by crates/xng-mode-vdl2/tools/asn1_tables.py from the ICAO "
                  "ATN ASN.1 modules in docs/asn1/ (" + ", ".join(MODULES) + ").",
        "roots": roots,
        "types": c.types,
    }
    json.dump(out, sys.stdout, separators=(",", ":"))
    sys.stdout.write("\n")


if __name__ == "__main__":
    main()
