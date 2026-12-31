#!/usr/bin/env python3
"""Mock ACP agent for crouton-acp tests.

Speaks just enough Agent Client Protocol over stdio: initialize,
session/new, and session/prompt. During the prompt it streams two
agent_message_chunk updates, asks session/request_permission once, and
echoes the permission outcome back in a final chunk so tests can assert
which option the client picked.
"""

import json
import sys


def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def read():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    return json.loads(line)


while True:
    msg = read()
    method = msg.get("method")
    msg_id = msg.get("id")
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {},
                "agentInfo": {"name": "mock-acp", "version": "0.0.1"},
                "authMethods": [],
            },
        })
    elif method == "session/new":
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": {"sessionId": "mock-session-1"},
        })
    elif method == "session/prompt":
        session_id = msg["params"]["sessionId"]
        for text in ("Hello ", "from mock. "):
            send({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": text},
                    },
                },
            })
        send({
            "jsonrpc": "2.0",
            "id": 9001,
            "method": "session/request_permission",
            "params": {
                "sessionId": session_id,
                "toolCall": {"toolCallId": "call-1", "title": "Run tests", "kind": "execute"},
                "options": [
                    {"optionId": "yes-once", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "no-once", "name": "Reject once", "kind": "reject_once"},
                ],
            },
        })
        answer = read()
        outcome = answer.get("result", {}).get("outcome", {})
        picked = outcome.get("optionId", outcome.get("outcome", "none"))
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": f"permission:{picked}"},
                },
            },
        })
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": {"stopReason": "end_turn"},
        })
    elif msg_id is not None:
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "error": {"code": -32601, "message": f"unknown method {method}"},
        })
