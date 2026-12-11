#!/usr/bin/env python3
"""ONNX Runtime GenAI -> OpenAI-compatible local HTTP bridge.

只用标准库起 HTTP 服务，推理交给 onnxruntime-genai。ForU 通过该桥接复用既有
OpenAiCompat 适配器，因此新引擎不需要改动聊天层。
"""

import argparse
import json
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import numpy as np

try:
    import onnxruntime_genai as og
except ImportError as exc:  # pragma: no cover - 安装失败时给出明确提示
    print(f"ONNX Runtime GenAI 未安装: {exc}", file=sys.stderr, flush=True)
    raise

MODEL_DIR = ""
MODEL_ID = ""
TOKENIZER = None
MODEL = None
MAX_CTX = 4096


def read_chat_template():
    import os

    for name in ("tokenizer_config.json", "genai_config.json"):
        path = os.path.join(MODEL_DIR, name)
        try:
            with open(path, "r", encoding="utf-8") as handle:
                data = json.load(handle)
        except Exception:
            continue
        template = data.get("chat_template")
        if isinstance(template, str) and template:
            return template
    return None


def build_prompt(messages):
    template = read_chat_template()
    if template and hasattr(TOKENIZER, "apply_chat_template"):
        try:
            return TOKENIZER.apply_chat_template(
                template,
                json.dumps(messages, ensure_ascii=False),
                add_generation_prompt=True,
            )
        except Exception as exc:
            print(f"chat template 应用失败，回退简单模板: {exc}", file=sys.stderr, flush=True)
    parts = []
    for message in messages:
        role = message.get("role", "user")
        content = message.get("content", "")
        if isinstance(content, list):
            content = " ".join(
                str(item.get("text", ""))
                for item in content
                if isinstance(item, dict)
            )
        parts.append(f"{role}: {content}")
    parts.append("assistant:")
    return "\n".join(parts) + "\n"


def next_token(generator):
    if hasattr(generator, "generate_next_token"):
        return generator.generate_next_token()
    if hasattr(generator, "compute_next_token"):
        return generator.compute_next_token()
    if hasattr(generator, "compute_logits"):
        generator.compute_logits()
        return generator.generate_next_token()
    raise RuntimeError("当前 onnxruntime-genai 版本没有可用的生成步进接口")


def token_id_of(generator):
    for getter in ("get_next_tokens", "get_sequence"):
        if not hasattr(generator, getter):
            continue
        try:
            value = getattr(generator, getter)(0 if getter == "get_sequence" else None)
            if value is None and getter == "get_next_tokens":
                value = generator.get_next_tokens()
            seq = list(value)
            if seq:
                return int(seq[-1])
        except TypeError:
            try:
                return int(list(getattr(generator, getter)())[-1])
            except Exception:
                pass
        except Exception:
            pass
    raise RuntimeError("无法从生成器读取 token id")


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_args):
        pass

    def _json(self, payload, status=200):
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path.startswith("/v1/models"):
            self._json({"object": "list", "data": [{"id": MODEL_ID, "object": "model"}]})
        elif self.path.startswith("/health"):
            self._json({"status": "ok"})
        else:
            self._json({"error": "not found"}, 404)

    def do_POST(self):
        if not self.path.startswith("/v1/chat/completions"):
            self._json({"error": "not found"}, 404)
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
            body = json.loads(self.rfile.read(length).decode("utf-8"))
            self._chat(body)
        except Exception as exc:
            print(f"请求失败: {exc}", file=sys.stderr, flush=True)
            self._json({"error": {"message": str(exc)}}, 500)

    def _sse(self, payload):
        chunk = b"data: " + json.dumps(payload, ensure_ascii=False).encode("utf-8") + b"\n\n"
        self.wfile.write(chunk)
        self.wfile.flush()

    def _chat(self, body):
        messages = body.get("messages") or []
        prompt = build_prompt(messages)
        params = og.GeneratorParams(MODEL)
        max_new = int(body.get("max_tokens") or body.get("max_new_tokens") or 512)
        options = {"max_length": min(MAX_CTX, max_new + 512)}
        temperature = body.get("temperature")
        top_p = body.get("top_p")
        if temperature is not None:
            options["temperature"] = float(temperature)
        if top_p is not None:
            options["top_p"] = float(top_p)
        try:
            params.set_search_options(**options)
        except TypeError:
            params.set_search_options(options)

        tokens = TOKENIZER.encode(prompt)
        injected = False
        try:
            params.input_ids = tokens
            injected = True
        except Exception:
            pass
        if not injected:
            try:
                params.prompt = prompt
                injected = True
            except Exception:
                pass
        if not injected:
            named = og.NamedTensors()
            named["input_ids"] = tokens
            params.set_inputs(named)

        generator = og.Generator(MODEL, params)
        has_stream = hasattr(TOKENIZER, "create_stream")
        stream = TOKENIZER.create_stream() if has_stream else None

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream; charset=utf-8")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Connection", "close")
        self.end_headers()
        self._sse({
            "choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}, "finish_reason": None}]
        })

        produced = 0
        while not generator.is_done() and produced < max_new:
            next_token(generator)
            token = token_id_of(generator)
            if stream is not None:
                text = stream.decode(token)
            else:
                text = TOKENIZER.decode(np.array([token], dtype=np.int32))
            if text:
                produced += 1
                self._sse({
                    "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": None}]
                })
        self._sse({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]})
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()


def main():
    global MODEL_DIR, MODEL_ID, MODEL, TOKENIZER, MAX_CTX
    parser = argparse.ArgumentParser()
    parser.add_argument("--model", required=True)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--host", default="127.0.0.1")
    args = parser.parse_args()

    MODEL_DIR = args.model
    MODEL_ID = args.model
    MODEL = og.Model(MODEL_DIR)
    TOKENIZER = MODEL.create_tokenizer() if hasattr(MODEL, "create_tokenizer") else og.Tokenizer(MODEL)
    try:
        MAX_CTX = int(getattr(MODEL, "context_length", 4096))
    except Exception:
        MAX_CTX = 4096

    server = ThreadingHTTPServer((args.host, args.port), Handler)
    # 这行是 ForU 侧识别监听端口的契约，格式与 mlx_lm.server 一致。
    print(f"Starting httpd at {args.host} on port {args.port}...", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
