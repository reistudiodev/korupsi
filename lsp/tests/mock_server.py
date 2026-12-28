"""A scripted language server for tests: keeps each document's text
(applying incremental changes), reports every word "error" as an error
and "warn" as a warning, answers hover, completion and definition, and
exits when a document contains "crash"."""
import json
import sys

docs = {}


def read():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            sys.exit(0)
        line = line.decode().strip()
        if not line:
            break
        key, _, value = line.partition(":")
        if key.lower() == "content-length":
            length = int(value)
    return json.loads(sys.stdin.buffer.read(length))


def send(msg):
    msg["jsonrpc"] = "2.0"
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()


def offset(text, pos):
    lines = text.split("\n")
    return sum(len(l) + 1 for l in lines[: pos["line"]]) + pos["character"]


def publish(uri):
    text = docs[uri]
    diags = []
    for n, line in enumerate(text.split("\n")):
        for word, severity in (("error", 1), ("warn", 2)):
            at = line.find(word)
            while at >= 0:
                diags.append({"range": {"start": {"line": n, "character": at}, "end": {"line": n, "character": at + len(word)}},
                              "severity": severity, "message": "found " + word, "source": "mock"})
                at = line.find(word, at + 1)
    send({"method": "textDocument/publishDiagnostics", "params": {"uri": uri, "diagnostics": diags}})
    if "crash" in text:
        sys.exit(3)


while True:
    msg = read()
    method, mid, params = msg.get("method"), msg.get("id"), msg.get("params") or {}
    if method == "initialize":
        send({"id": mid, "result": {"capabilities": {"textDocumentSync": 2, "hoverProvider": True,
                                                     "completionProvider": {"triggerCharacters": ["."]}, "definitionProvider": True}}})
    elif method == "textDocument/didOpen":
        doc = params["textDocument"]
        docs[doc["uri"]] = doc["text"]
        publish(doc["uri"])
    elif method == "textDocument/didChange":
        uri = params["textDocument"]["uri"]
        for change in params["contentChanges"]:
            text = docs[uri]
            if "range" in change:
                a, b = offset(text, change["range"]["start"]), offset(text, change["range"]["end"])
                docs[uri] = text[:a] + change["text"] + text[b:]
            else:
                docs[uri] = change["text"]
        publish(uri)
    elif method == "textDocument/hover":
        p = params["position"]
        send({"id": mid, "result": {"contents": {"kind": "markdown", "value": "hover at %d:%d" % (p["line"], p["character"])}}})
    elif method == "textDocument/completion":
        send({"id": mid, "result": {"isIncomplete": False, "items": [{"label": "alpha", "kind": 3}, {"label": "beta", "kind": 6}]}})
    elif method == "textDocument/definition":
        send({"id": mid, "result": {"uri": params["textDocument"]["uri"], "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}}})
    elif method == "mock/text":
        send({"id": mid, "result": docs.get(params["uri"])})
    elif method == "shutdown":
        send({"id": mid, "result": None})
    elif method == "exit":
        sys.exit(0)
    elif mid is not None:
        send({"id": mid, "error": {"code": -32601, "message": "unknown " + method}})
