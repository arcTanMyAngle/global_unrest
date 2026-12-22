"""Fetch an NPU-ready small LLM (OpenVINO org on Hugging Face) and smoke-test it."""
import sys, time, pathlib
from huggingface_hub import HfApi, snapshot_download
root = pathlib.Path(__file__).resolve().parents[2] / "target" / "npu"
ids = {m.id for m in HfApi().list_models(author="OpenVINO", search="Qwen", limit=500)}
prefs = ["OpenVINO/Qwen2.5-1.5B-Instruct-int4-cw-ov", "OpenVINO/Qwen3-1.7B-int4-cw-ov",
         "OpenVINO/Qwen2.5-1.5B-Instruct-int4-ov", "OpenVINO/Qwen3-1.7B-int4-ov"]
pick = next((p for p in prefs if p in ids), None)
print("small cw/int4 candidates:", sorted(i for i in ids if ("1.5B" in i or "1.7B" in i or "0.5B" in i or "0.6B" in i) and "int4" in i))
if not pick: sys.exit("no preferred model found")
dest = root / "models" / pick.split("/")[1]
snapshot_download(pick, local_dir=dest)
print("model", pick, "->", dest, round(sum(f.stat().st_size for f in dest.rglob("*") if f.is_file())/1e9, 2), "GB")
import openvino_genai as g
log = "error: unused import: `std::collections::HashMap`\n --> crates/renderer/src/glyphs.rs:42:5\n   = note: `-D unused-imports` implied by `-D warnings`\nerror: could not compile `renderer` (lib) due to 1 previous error"
prompt = "Summarize this Rust build failure as ONE line: tool: problem at file:line.\n\n" + log
for dev in ("NPU", "GPU"):
    try:
        t = time.time(); p = g.LLMPipeline(str(dest), dev, CACHE_DIR=str(root / "cache")); load = time.time() - t
        t = time.time(); out = p.generate(prompt, max_new_tokens=40); gen = time.time() - t
        print(f"{dev} OK load {load:.1f}s gen {gen:.1f}s -> {str(out).strip()!r}"); break
    except Exception as e:
        print(dev, "failed:", str(e)[:400])
