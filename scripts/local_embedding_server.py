#!/usr/bin/env python3
"""Local OpenAI-compatible embedding server for BAAI/bge-m3 ONNX (CPU ONNX Runtime).

Serves POST /v1/embeddings and GET /v1/models (plus /health) with bge-m3 CLS pooling
and L2 normalization (dim=1024, matching MemTrace embeddings_mp_default vector(1024)).
No external API calls or API keys required; suitable for data_residency_local_only=true.

Dependencies: pip install "onnxruntime>=1.20" "tokenizers>=0.20,<1.0" numpy
  (tokenizers 1.x changed Tokenizer methods; 0.22.x API is used/tested.)

Usage:
  python scripts/local_embedding_server.py \
    --model-dir ~/.cache/memtrace-models/bge-m3-int8 --port 18771
"""
import argparse
import json
import math
import os
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import numpy as np
import onnxruntime as ort
from tokenizers import Tokenizer


class BgeM3OnnxEngine:
    def __init__(self, model_dir: Path, max_length: int, threads: int, batch_size: int, model_file: str = ""):
        self.model_dir = model_dir
        self.max_length = max_length
        self.batch_size = max(1, batch_size)
        self.lock = threading.Lock()

        chosen = model_file or ("model_int8.onnx" if (model_dir / "model_int8.onnx").exists() else "model.onnx")
        opts = ort.SessionOptions()
        opts.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
        opts.intra_op_num_threads = max(1, threads)
        opts.inter_op_num_threads = 1
        self.session = ort.InferenceSession(str(model_dir / chosen), sess_options=opts, providers=["CPUExecutionProvider"])
        self.input_names = {i.name for i in self.session.get_inputs()}

        self.tok = Tokenizer.from_file(str(model_dir / "tokenizer.json"))
        pad_id = self.tok.token_to_id("<pad>")
        self.pad_id = pad_id if pad_id is not None else 1
        self.dim = 1024
        cfg_path = model_dir / "config.json"
        if cfg_path.exists():
            try:
                self.dim = int(json.loads(cfg_path.read_text(encoding="utf-8")).get("hidden_size", 1024))
            except Exception:
                pass

    def embed_batch(self, texts):
        out = []
        for start in range(0, len(texts), self.batch_size):
            chunk = texts[start:start + self.batch_size]
            encs = [list(self.tok.encode(t if t else " ").ids)[:self.max_length] for t in chunk]
            maxlen = max(len(ids) for ids in encs) if encs else 1
            maxlen = max(1, maxlen)
            b = len(encs)
            input_ids = np.full((b, maxlen), self.pad_id, dtype=np.int64)
            attn = np.zeros((b, maxlen), dtype=np.int64)
            token_type_ids = np.zeros((b, maxlen), dtype=np.int64)
            for i, ids in enumerate(encs):
                n = len(ids)
                if n:
                    input_ids[i, :n] = ids
                    attn[i, :n] = 1
            feed = {}
            if "input_ids" in self.input_names:
                feed["input_ids"] = input_ids
            if "attention_mask" in self.input_names:
                feed["attention_mask"] = attn
            if "token_type_ids" in self.input_names:
                feed["token_type_ids"] = token_type_ids
            with self.lock:
                outputs = self.session.run(None, feed)
            hidden = next(o for o in outputs if o.ndim == 3)
            cls = np.asarray(hidden[:, 0, :], dtype=np.float32)
            norms = np.linalg.norm(cls, axis=1, keepdims=True)
            norms = np.where(norms < 1e-12, 1.0, norms)
            norm_vecs = cls / norms
            for row in norm_vecs:
                vec = [float(x) for x in row.tolist()]
                if not all(math.isfinite(x) for x in vec):
                    raise RuntimeError("non-finite embedding produced by ONNX model")
                out.append(vec)
            self.last_prompt_tokens = getattr(self, "last_prompt_tokens", 0)
        return out


def make_handler(engine, model_name):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        timeout = 120

        def log_message(self, fmt, *args):
            pass

        def _send(self, code, obj):
            body = json.dumps(obj, ensure_ascii=False).encode("utf-8")
            try:
                self.send_response(code)
                self.send_header("Content-Type", "application/json; charset=utf-8")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError):
                pass

        def do_GET(self):
            if self.path in ("/health", "/healthz"):
                self._send(200, {"ok": True, "model": model_name, "dim": engine.dim})
            elif self.path.rstrip("/").endswith("/models"):
                self._send(200, {"object": "list", "data": [{"id": model_name, "object": "model", "owned_by": "local-bge-m3-onnx"}]})
            else:
                self._send(404, {"error": {"message": "not found"}})

        def do_POST(self):
            if not self.path.rstrip("/").endswith("/embeddings"):
                self._send(404, {"error": {"message": "not found"}})
                return
            try:
                length = int(self.headers.get("Content-Length", "0"))
                payload = json.loads(self.rfile.read(length).decode("utf-8"))
                inp = payload.get("input", [])
                texts = [inp] if isinstance(inp, str) else list(inp)
                vecs = engine.embed_batch(texts)
                self._send(200, {
                    "object": "list",
                    "data": [{"object": "embedding", "index": i, "embedding": v} for i, v in enumerate(vecs)],
                    "model": payload.get("model") or model_name,
                    "usage": {"prompt_tokens": len(texts), "total_tokens": len(texts)},
                })
            except Exception as e:
                self._send(500, {"error": {"message": str(e)}})

    return Handler


def make_server(host, port, handler_cls):
    class Server(ThreadingHTTPServer):
        request_queue_size = 128
        daemon_threads = True
        allow_reuse_address = True

    return Server((host, port), handler_cls)


def main():
    ap = argparse.ArgumentParser()
    default_dir = Path.home() / ".cache" / "memtrace-models" / "bge-m3-int8"
    ap.add_argument("--model-dir", default=str(default_dir))
    ap.add_argument("--model-file", default="", help="ONNX file name inside --model-dir (default: model_int8.onnx if present else model.onnx)")
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=18771)
    ap.add_argument("--max-length", type=int, default=1024)
    ap.add_argument("--batch-size", type=int, default=16)
    ap.add_argument("--threads", type=int, default=min(8, os.cpu_count() or 4))
    args = ap.parse_args()

    engine = BgeM3OnnxEngine(Path(args.model_dir), args.max_length, args.threads, args.batch_size, args.model_file)
    model_name = "bge-m3"
    srv_cls = make_handler(engine, model_name)
    srv = make_server(args.host, args.port, srv_cls)
    print(f"bge-m3 ONNX server ready on http://{args.host}:{args.port}/v1 (dim={engine.dim})", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    main()
