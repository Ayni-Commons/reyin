"""Generates tests/corpus/conditions.json. The expectations come from this script (exact
decimals via Python Decimal), independent of the Rust evaluator. Run: python3 tests/corpus/gen_conditions.py"""
import os
import json
from decimal import Decimal

# value encoding in the file: str -> text, int -> number, bool -> boolean, null -> empty,
# {"decimal": "1.50"} -> decimal number. Expect: true | false | "error".
def kind(v):
    if v is None or v == "": return "empty"
    if isinstance(v, bool): return "bool"
    if isinstance(v, int): return "num"
    if isinstance(v, dict): return "num"
    if isinstance(v, str): return "text"
def num(v):
    return Decimal(v["decimal"]) if isinstance(v, dict) else Decimal(v)
def okind(o):
    if isinstance(o, bool): return "bool"
    if isinstance(o, int): return "num"
    return "text"

def cmp_eval(op, v, operand):
    k = kind(v)
    if k == "empty": return False
    if op in ("eq","ne"):
        if k != okind(operand): return "error"
        if k == "num": eq = num(v) == Decimal(operand)
        else: eq = v == operand
        return eq if op == "eq" else (not eq)
    if op in ("gt","ge","lt","le"):
        if k != "num" or okind(operand) != "num": return "error"
        a, b = num(v), Decimal(operand)
        return {"gt":a>b,"ge":a>=b,"lt":a<b,"le":a<=b}[op]
    if op == "in":
        if k == "bool": return "error"
        res = False; bad = False
        for o in operand:
            if okind(o) != k: bad = True
            elif k == "num": res |= num(v) == Decimal(o)
            else: res |= v == o
        return "error" if bad else res
    if op in ("contains","starts_with","ends_with"):
        if k != "text" or okind(operand) != "text": return "error"
        return {"contains": operand in v, "starts_with": v.startswith(operand), "ends_with": v.endswith(operand)}[op]

cases = []
def add(cid, cond, value, expect, **extra):
    c = {"id": cid, "condition": cond, "value": value, "expect": expect}
    c.update(extra); cases.append(c)

values = [("text", "abc"), ("text-empty-string", ""), ("text-ci", "ABC"), ("int", 2), ("int-zero", 0), ("neg", -3),
          ("dec", {"decimal": "2.5"}), ("dec-int", {"decimal": "2.0"}), ("dec-exp", {"decimal": "1.5e3"}), ("dec-neg", {"decimal": "-0.5"}),
          ("dec-near", {"decimal": "1.9999999999999999999999"}), ("big", {"decimal": "9223372036854775807.5"}),
          ("bool-true", True), ("bool-false", False), ("empty", None)]
operands = {
    "eq": ["abc", 2, True, "ABC"], "ne": ["abc", 2, False],
    "gt": [1, 2, "1", True], "ge": [2, 3, "2"], "lt": [3, 2, 0], "le": [2, 1, True],
    "contains": ["b", "", "B", 2], "starts_with": ["ab", "bc", 1], "ends_with": ["bc", "ab", False],
}
n = 0
for vname, v in values:
    for op, ops in operands.items():
        for o in ops:
            n += 1
            cond = {"op": op, "path": "value.k", "value": o}
            add(f"cmp-{n:03d}-{vname}-{op}", cond, {"k": v}, cmp_eval(op, v, o))
inops = [["abc", "x"], [2, 5], [True], ["a", 1], [], [-3, 0], [2, "2"]]
for vname, v in values:
    for lst in inops:
        n += 1
        add(f"in-{n:03d}-{vname}", {"op": "in", "path": "value.k", "value": lst}, {"k": v}, cmp_eval("in", v, lst))
# missing key behaves as empty
for op, o in [("eq","a"),("ne","a"),("gt",1),("contains","a")]:
    n += 1
    add(f"missing-{n:03d}-{op}", {"op": op, "path": "value.k", "value": o}, {}, False)
# exists
for vname, v in values:
    n += 1
    expect = kind(v) != "empty"
    add(f"exists-{n:03d}-{vname}", {"exists": "value.k"}, {"k": v}, expect)
add("exists-missing", {"exists": "value.k"}, {}, False)
# not: negates the child; not of a comparison on an empty cell is true
add("not-empty-eq", {"not": {"op": "eq", "path": "value.k", "value": "a"}}, {"k": None}, True)
add("not-filled-eq", {"not": {"op": "eq", "path": "value.k", "value": "a"}}, {"k": "a"}, False)
add("not-error", {"not": {"op": "gt", "path": "value.k", "value": 1}}, {"k": "text"}, "error")
add("not-exists", {"not": {"exists": "value.k"}}, {"k": None}, True)
# all / any, including the decision that an error in any child dominates
T = {"op": "eq", "path": "value.k", "value": "a"}
F = {"op": "eq", "path": "value.k", "value": "b"}
E = {"op": "gt", "path": "value.k", "value": 1}   # error on text
add("all-tt", {"all": [T, T]}, {"k": "a"}, True)
add("all-tf", {"all": [T, F]}, {"k": "a"}, False)
add("all-ft", {"all": [F, T]}, {"k": "a"}, False)
add("any-ff", {"any": [F, F]}, {"k": "a"}, False)
add("any-ft", {"any": [F, T]}, {"k": "a"}, True)
add("any-tf", {"any": [T, F]}, {"k": "a"}, True)
add("all-false-then-error", {"all": [F, E]}, {"k": "a"}, "error", note="an error in any child dominates; no short circuit hides it")
add("all-error-then-false", {"all": [E, F]}, {"k": "a"}, "error")
add("any-true-then-error", {"any": [T, E]}, {"k": "a"}, "error")
add("any-error-then-true", {"any": [E, T]}, {"k": "a"}, "error")
add("single-entry-all", {"all": [T]}, {"k": "a"}, True)
add("nested", {"all": [{"any": [F, T]}, {"not": F}]}, {"k": "a"}, True)
add("two-keys", {"all": [{"op": "gt", "path": "value.qty", "value": 0}, {"op": "eq", "path": "value.sku", "value": "S1"}]}, {"qty": 3, "sku": "S1"}, True)
add("two-keys-one-empty", {"all": [{"op": "gt", "path": "value.qty", "value": 0}, {"op": "eq", "path": "value.sku", "value": "S1"}]}, {"qty": 3, "sku": None}, False)
add("order-pack-qty", {"op": "gt", "path": "value.qty", "value": 0}, {"qty": None}, False)
add("order-pack-qty-zero", {"op": "gt", "path": "value.qty", "value": 0}, {"qty": 0}, False)
add("order-pack-qty-two", {"op": "gt", "path": "value.qty", "value": 0}, {"qty": 2}, True)
# raw-cell leaves (pack only)
add("cell-nonempty", {"nonEmpty": {"by-header": "postcode"}}, {}, True, cells={"postcode": "01000-000"}, packOnly=True)
add("cell-nonempty-blank", {"nonEmpty": {"by-header": "postcode"}}, {}, False, cells={"postcode": ""}, packOnly=True)
add("cell-nonempty-spaces", {"nonEmpty": {"by-header": "postcode"}}, {}, True, cells={"postcode": " "}, packOnly=True, note="raw cell: whitespace is not empty")
add("cell-empty", {"empty": {"by-header": "postcode"}}, {}, True, cells={"postcode": ""}, packOnly=True)
add("cell-empty-filled", {"empty": {"by-header": "postcode"}}, {}, False, cells={"postcode": "x"}, packOnly=True)
add("cell-with-not", {"not": {"nonEmpty": {"by-header": "postcode"}}}, {}, True, cells={"postcode": ""}, packOnly=True)
# grammar negatives: both evaluators reject these before evaluation
bad = [
    ("reject-matches", {"op": "matches", "path": "value.k", "value": "a"}),
    ("reject-regex-key", {"regex": "a.*"}),
    ("reject-eval", {"eval": "1+1"}),
    ("reject-expr", {"expr": "k == 1"}),
    ("reject-two-forms", {"exists": "value.k", "not": {"exists": "value.k"}}),
    ("reject-empty-all", {"all": []}),
    ("reject-empty-any", {"any": []}),
    ("reject-17-entries", {"any": [{"exists": "value.k"}] * 17}),
    ("reject-op-missing-value", {"op": "eq", "path": "value.k"}),
    ("reject-extra-key", {"op": "eq", "path": "value.k", "value": "a", "x": 1}),
    ("reject-array-for-eq", {"op": "eq", "path": "value.k", "value": ["a"]}),
    ("reject-scalar-for-in", {"op": "in", "path": "value.k", "value": "a"}),
    ("reject-float-operand", {"op": "eq", "path": "value.k", "value": 1.5}),
    ("reject-null-operand", {"op": "eq", "path": "value.k", "value": None}),
    ("reject-object-operand", {"op": "eq", "path": "value.k", "value": {"a": 1}}),
    ("reject-65-in", {"op": "in", "path": "value.k", "value": list(range(65))}),
    ("reject-nested-in-array", {"op": "in", "path": "value.k", "value": [[1]]}),
]
deep = {"exists": "value.k"}
for _ in range(8): deep = {"not": deep}      # depth 9
bad.append(("reject-depth-9", deep))
wide = {"all": [{"exists": "value.k"} for _ in range(16)]}
bad.append(("reject-65-nodes", {"all": [wide, wide, wide, wide, {"exists": "value.k"}]}))
for cid, cond in bad:
    add(cid, cond, {}, "parse-error")
# the limits that are accepted
ok_deep = {"exists": "value.k"}
for _ in range(7): ok_deep = {"not": ok_deep}   # depth 8
add("accept-depth-8", ok_deep, {"k": "a"}, False)
add("accept-16-entries", {"all": [{"exists": "value.k"}] * 16}, {"k": "a"}, True)
add("accept-64-in", {"op": "in", "path": "value.k", "value": list(range(64))}, {"k": 63}, True)
add("accept-64-nodes", {"all": [wide, wide, wide, {"all": [{"exists": "value.k"}] * 11}]}, {"k": "a"}, True)
add("exact-bytes-no-case-folding", {"op": "eq", "path": "value.k", "value": "straße"}, {"k": "STRASSE"}, False)
add("utf8-contains", {"op": "contains", "path": "value.k", "value": "é"}, {"k": "café"}, True)
doc = {
  "format": "reyin-condition-vectors",
  "version": 1,
  "description": "Shared vectors of the include-condition grammar and its typed evaluation (label packs LP-700; the flow evaluator consumes the same file). Value encoding: a JSON string is text, an integer is a number, a boolean is a boolean, null or a missing key is an empty or missing cell, and {\"decimal\": \"1.50\"} is an exact decimal number. expect is true, false, \"error\" (an evaluation error: pack-include-error) or \"parse-error\" (the condition is rejected before evaluation). Cases with packOnly use the raw-cell leaves nonEmpty and empty, which only the pack evaluator has; cells maps a header to the raw cell text. Decisions: numbers compare as exact decimals, text byte for byte without case folding; an empty or missing value makes every comparison false whatever the operand; an operand of the wrong kind is an error; not negates its child; all and any evaluate every child and an error in any child is the result.",
  "cases": cases,
}
open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "conditions.json"), "w").write(json.dumps(doc, indent=1, ensure_ascii=False) + "\n")
print(len(cases))
from collections import Counter
print(Counter(str(c["expect"]) for c in cases))
