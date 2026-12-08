import json
import signal
import subprocess
import sys
import time

descendant = None


def read_frame():
    line = sys.stdin.buffer.readline()
    if not line:
        raise EOFError
    return json.loads(line)


def send_frame(value):
    sys.stdout.write(json.dumps(value, separators=(",", ":")) + "\n")
    sys.stdout.flush()


def response(request_id, result):
    send_frame({"jsonrpc": "2.0", "id": request_id, "result": result})


def stop_descendant(signum, frame):
    if descendant is not None:
        try:
            descendant.wait(timeout=1)
        except subprocess.TimeoutExpired:
            descendant.kill()
            descendant.wait()
    raise SystemExit(0)


def run(mode, pid_file=None):
    global descendant
    while True:
        request = read_frame()
        method = request.get("method")
        request_id = request.get("id")
        if method == "initialize":
            response(
                request_id,
                {
                    "protocolVersion": 1,
                    "agentInfo": {"name": "fixture", "version": "1"},
                    "agentCapabilities": (
                        {"sessionCapabilities": {"close": {}}} if mode == "closing" else {}
                    ),
                    "authMethods": [
                        {"id": "fixture.cached", "name": "Fixture login", "kind": "agent"}
                    ],
                },
            )
        elif method == "session/new":
            if mode == "descendant":
                signal.signal(signal.SIGTERM, stop_descendant)
                descendant = subprocess.Popen([sys.executable, __file__, "sleep"])
                with open(pid_file, "w", encoding="ascii") as output:
                    output.write(str(descendant.pid))
            response(request_id, {"sessionId": "fixture-session"})
            if mode == "pressure":
                padding = "x" * 32768
                for index in range(40):
                    send_frame(
                        {
                            "jsonrpc": "2.0",
                            "method": "fixture/pressure",
                            "params": {"index": index, "padding": padding},
                        }
                    )
                sys.stderr.buffer.write(b"s" * (2 * 1024 * 1024))
                sys.stderr.buffer.flush()
            elif mode == "blocked_stdin":
                sys.stderr.buffer.write(b"s" * (2 * 1024 * 1024))
                sys.stderr.buffer.flush()
                with open(pid_file, "w", encoding="ascii") as output:
                    output.write("ready")
                while True:
                    time.sleep(1)
        elif method == "session/prompt":
            prompt = request
            if mode == "exit_pending":
                return 0

            if mode in ("pressure", "permission_idle"):
                permission_id = 91
                send_frame(
                    {
                        "jsonrpc": "2.0",
                        "id": permission_id,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "fixture-session",
                            "toolCall": {"title": "Fixture operation"},
                            "options": [
                                {
                                    "optionId": "fixture.allow",
                                    "name": "Allow once",
                                    "kind": "allow_once",
                                }
                            ],
                        },
                    }
                )
                permission = read_frame()
                outcome = (
                    permission.get("result", {})
                    .get("outcome", {})
                    .get("outcome")
                )
                option_id = (
                    permission.get("result", {})
                    .get("outcome", {})
                    .get("optionId")
                )
                if (
                    permission.get("id") != permission_id
                    or outcome != "selected"
                    or option_id != "fixture.allow"
                ):
                    return 9

            send_frame(
                {
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "fixture-session",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "messageId": "fixture-message",
                            "content": {"type": "text", "text": "fixture turn complete"},
                        },
                    },
                }
            )
            response(
                prompt["id"],
                {"stopReason": "end_turn"},
            )
            return 0
        elif method == "session/cancel":
            continue
        elif method == "session/close" and mode == "closing":
            with open(pid_file, "a", encoding="ascii") as output:
                output.write(request["params"]["sessionId"] + "\n")
            response(request_id, {})
        else:
            return 8


if __name__ == "__main__":
    if len(sys.argv) >= 2 and sys.argv[1] == "sleep":
        while True:
            time.sleep(1)
    if len(sys.argv) < 2:
        raise SystemExit(2)
    raise SystemExit(run(sys.argv[1], sys.argv[2] if len(sys.argv) > 2 else None))
