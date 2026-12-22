"""One-line headline for a build/test log. Exact regex first (free, precise);
the local NPU model only for logs regex can't read. Never sends anything off
the machine. Run with target/npu/venv (see docs/DEVELOPMENT.md)."""
import re, sys, pathlib
ROOT = pathlib.Path(__file__).resolve().parents[2]
MODEL = ROOT / "target" / "npu" / "models" / "Qwen2.5-1.5B-Instruct-int4-ov"
text = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8", errors="replace")
lines = text.splitlines()
hits = []
for i, l in enumerate(lines):
    m = re.match(r"\s*(error(?:\[\w+\])?): (.+)", l)
    if m and not m.group(2).startswith(("could not compile", "aborting")):
        loc = next((re.search(r"--> (\S+)", n).group(1) for n in lines[i+1:i+4] if "-->" in n), "")
        hits.append(f"{m.group(2)} at {loc}" if loc else m.group(2))
    m = re.search(r"panicked at (\S+?):?\s*$|panicked at '(.+?)', (\S+)", l)
    if m: hits.append(f"panic at {m.group(1) or m.group(3)}")
    m = re.match(r"test (\S+) \.\.\. FAILED", l)
    if m: hits.append(f"test failed: {m.group(1)}")
if hits:
    more = f" (+{len(hits)-1} more)" if len(hits) > 1 else ""
    print(hits[0] + more); sys.exit(0)
if not MODEL.exists():
    print("no known error pattern; NPU model not installed"); sys.exit(0)
import openvino_genai as g
tail = "\n".join(lines[-60:])
p = g.LLMPipeline(str(MODEL), "NPU", CACHE_DIR=str(MODEL.parent.parent / "cache"))
out = p.generate("In ONE short line, say what failed and where (file:line if shown). Log:\n" + tail, max_new_tokens=40)
first = str(out).strip().splitlines()[0]
print("[npu] " + re.split(r"(?<=\.)\s", first)[0][:160])
