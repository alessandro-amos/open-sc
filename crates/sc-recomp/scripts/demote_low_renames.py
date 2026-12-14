#!/usr/bin/env python3
"""P1-2 (ADVERSARIAL_AUDIT_PRE_RUST.md §3.3): rebaixa para `status = "proposed"` todo [[rename]] de
confiança `low` em metadata/renames.toml. Determinístico e idempotente; só troca a linha `status`
dos blocos afetados (o resto do arquivo fica byte a byte igual).

Regras (na ordem):
  1. `evidence` começa com `[low]`                                   → proposed
  2. herdado (`evidence = "herdado de <Base> (+0xNN na base)..."`): confiança do nome na base,
     seguindo a cadeia de heranças; base `low` ou não resolvida      → proposed
  3. classes com nomes provadamente inventados pela auditoria (`codec_setup_info` do Tremor,
     `AkSIMDSpeakerVolumes` do Wwise): todos os nomes, qualquer confiança → proposed
  `[high]`/`[medium]` (diretos ou herdados) continuam `approved`.

uso: demote_low_renames.py metadata/renames.toml [--check]
"""
import re
import sys
from collections import Counter

FORCED_SCOPES = ("codec_setup_info", "AkSIMDSpeakerVolumes")
INH = re.compile(r"herdado de (.*) \(\+0x([0-9a-f]+) na base\)")


def main():
    path = sys.argv[1]
    check = "--check" in sys.argv[2:]
    text = open(path, encoding="utf-8").read()
    # blocos: o separador é a linha `[[...]]`; preserva tudo entre eles
    parts = re.split(r"(?m)^(?=\[\[)", text)
    recs = {}
    for i, b in enumerate(parts):
        if not b.startswith("[[rename]]\n"):
            continue

        def g(k):
            m = re.search(r'(?m)^%s = "(.*)"$' % k, b)
            return m.group(1) if m else None

        ev = g("evidence") or ""
        m = re.match(r"\[(low|medium|high)\]", ev)
        recs[(g("scope"), g("from"))] = (i, m.group(1) if m else None, ev, g("status"))

    def conf(key, depth=0):
        r = recs.get(key)
        if r is None or depth > 16:
            return None
        if r[1] is not None:
            return r[1]
        m = INH.match(r[2])
        if not m:
            return None
        return conf((m.group(1), "m_0x" + m.group(2)), depth + 1)

    st = Counter()
    changed = 0
    for key, (i, c, ev, status) in sorted(recs.items(), key=lambda x: x[1][0]):
        eff = conf(key)
        forced = any(s in (key[0] or "") for s in FORCED_SCOPES)
        why = "forced" if forced else ("low" if eff == "low" else ("unresolved" if eff is None else None))
        kind = (c or ("inherited-" + str(eff)))
        st[(kind, "proposed" if why else "approved")] += 1
        if why and status == "approved":
            parts[i] = parts[i].replace('\nstatus = "approved"\n', '\nstatus = "proposed"\n', 1)
            changed += 1
        if not why and status != "approved":
            print(f"AVISO: {key} {kind} não está approved ({status}); não alterado", file=sys.stderr)
    new = "".join(parts)
    old_hdr = "# --- naming v2 (name_classes.py): 28466 renames `approved` de campos m_0x* (3583 classes) ---"
    note = (
        "# --- naming v2 (name_classes.py): 28466 renames de campos m_0x* (3583 classes) ---\n"
        "# P1-2 (ADVERSARIAL_AUDIT_PRE_RUST.md §3.3, crates/sc-recomp/scripts/demote_low_renames.py): confiança `low`\n"
        "# (direta, herdada de base `low`) e as classes codec_setup_info/AkSIMDSpeakerVolumes rebaixadas para\n"
        "# `proposed` (hipóteses, não aplicadas); só `[high]`/`[medium]` (diretos ou herdados) ficam `approved`."
    )
    if old_hdr in new:
        new = new.replace(old_hdr, note, 1)
    for k in sorted(st):
        print(f"{k[0]:>18} → {k[1]}: {st[k]}")
    tot = Counter()
    for (k, s), n in st.items():
        tot[s] += n
    print(f"total approved={tot['approved']} proposed(rebaixados pelas regras)={tot['proposed']} | linhas status trocadas agora: {changed}")
    if check:
        sys.exit(1 if changed else 0)
    if new != text:
        open(path, "w", encoding="utf-8").write(new)


if __name__ == "__main__":
    main()
