"""A small JSON Schema validator (the subset of draft 2020-12 that spec/schemas uses).

Supported: type, const, enum, properties, required, items, additionalProperties (schema form),
anyOf, oneOf, minimum, maximum, $ref (to "#/..." in the same document, or to the spec's own
$id base, which maps to files in spec/schemas). Standard library only.
"""
import json
import os

BASE = "https://github.com/diane-memory/state/spec/schemas/"

_TYPES = {
    "object": lambda v: isinstance(v, dict),
    "array": lambda v: isinstance(v, list),
    "string": lambda v: isinstance(v, str),
    "integer": lambda v: isinstance(v, int) and not isinstance(v, bool),
    "number": lambda v: isinstance(v, (int, float)) and not isinstance(v, bool),
    "boolean": lambda v: isinstance(v, bool),
    "null": lambda v: v is None,
}


class Schemas:
    def __init__(self, folder):
        self.folder = folder
        self.docs = {}

    def doc(self, rel):
        if rel not in self.docs:
            with open(os.path.join(self.folder, rel)) as f:
                self.docs[rel] = json.load(f)
        return self.docs[rel]

    def method(self, name, part):
        """The schema of a method's params or result, and its document."""
        rel = f"methods/{name}.json"
        try:
            d = self.doc(rel)
        except FileNotFoundError:
            return None, None
        return d["$defs"][part], rel

    def errors(self, value, schema, rel, path="$", limit=5):
        out = []
        self._check(value, schema, rel, path, out)
        return out[:limit]

    def _resolve(self, ref, rel):
        if ref.startswith(BASE):
            target, _, frag = ref[len(BASE):].partition("#")
            rel = target
        elif ref.startswith("#"):
            frag = ref[1:]
        else:
            raise ValueError(f"unsupported $ref {ref}")
        node = self.doc(rel)
        for part in [p for p in frag.split("/") if p]:
            node = node[part]
        return node, rel

    def _check(self, v, s, rel, path, out):
        if s is True or s == {}:
            return
        if "$ref" in s:
            target, trel = self._resolve(s["$ref"], rel)
            self._check(v, target, trel, path, out)
        if "type" in s:
            types = s["type"] if isinstance(s["type"], list) else [s["type"]]
            if not any(_TYPES[t](v) for t in types):
                out.append(f"{path}: expected {'/'.join(types)}, got {json.dumps(v)[:80]}")
                return
        if "const" in s and v != s["const"]:
            out.append(f"{path}: expected {json.dumps(s['const'])}, got {json.dumps(v)[:80]}")
        if "enum" in s and v not in s["enum"]:
            out.append(f"{path}: {json.dumps(v)[:80]} is not one of {s['enum']}")
        if "minimum" in s and isinstance(v, (int, float)) and v < s["minimum"]:
            out.append(f"{path}: {v} < {s['minimum']}")
        if "maximum" in s and isinstance(v, (int, float)) and v > s["maximum"]:
            out.append(f"{path}: {v} > {s['maximum']}")
        if isinstance(v, dict):
            for k in s.get("required", []):
                if k not in v:
                    out.append(f"{path}: missing '{k}'")
            props = s.get("properties", {})
            for k, sub in props.items():
                if k in v:
                    self._check(v[k], sub, rel, f"{path}.{k}", out)
            ap = s.get("additionalProperties")
            if isinstance(ap, dict):
                for k, x in v.items():
                    if k not in props:
                        self._check(x, ap, rel, f"{path}.{k}", out)
        if isinstance(v, list) and "items" in s:
            for i, x in enumerate(v):
                self._check(x, s["items"], rel, f"{path}[{i}]", out)
        for key in ("anyOf", "oneOf"):
            if key in s:
                fits = []
                for sub in s[key]:
                    e = []
                    self._check(v, sub, rel, path, e)
                    fits.append(not e)
                n = sum(fits)
                if n == 0:
                    out.append(f"{path}: matches none of {key}")
                elif key == "oneOf" and n > 1:
                    out.append(f"{path}: matches {n} of oneOf")
