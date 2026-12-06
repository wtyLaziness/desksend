#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH LicenseRef-OpenSSL-Exception
"""检查 Linux core 在正常断开、再次连接时是否及时析构 TCP socket 对象。"""

import argparse
import os
from pathlib import Path
import signal
import socket
import struct
import subprocess
import tempfile
import time


def read_exact(sock, n):
    data = bytearray()
    while len(data) < n:
        chunk = sock.recv(n - len(data))
        if not chunk:
            raise RuntimeError("对端在完整协议帧之前断开")
        data.extend(chunk)
    return bytes(data)


def read_packet(sock):
    size, = struct.unpack(">I", read_exact(sock, 4))
    return read_exact(sock, size)


def send_packet(sock, payload):
    sock.sendall(struct.pack(">I", len(payload)) + payload)


def connect(port, process):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline and process.poll() is None:
        try:
            return socket.create_connection(("127.0.0.1", port), timeout=5)
        except ConnectionRefusedError:
            time.sleep(0.1)
    raise RuntimeError("独立回环服务器未开始监听")


def run(core, work):
    layout = work / "layout.conf"
    layout.write_text("section: links\n host:\n  right = peer\n peer:\n  left = host\nend\n", encoding="utf-8")
    with socket.socket() as available:
        available.bind(("127.0.0.1", 0))
        port = available.getsockname()[1]

    config = work / "settings.conf"
    config.write_text(f"""[core]
computerName=host
interface=127.0.0.1
port={port}
[computer_host]
name=host
[computer_peer]
name=peer
[server]
externalConfig=true
externalConfigFile={layout}
protocol=synergy
[security]
tlsEnabled=false
[log]
level=DEBUG
""", encoding="utf-8")

    # 断开协议本身已调用 close()，只有析构时的断点才能区分关闭句柄与释放对象。
    destroyed = work / "destructions"
    destroyed.touch()
    commands = work / "gdb.commands"
    commands.write_text(f"""set pagination off
set confirm off
set debuginfod enabled off
set breakpoint pending off
handle SIGPIPE nostop noprint pass
break TCPSocket::~TCPSocket
commands
silent
python open({str(destroyed)!r}, 'ab').write(b'X')
continue
end
run
""", encoding="utf-8")

    # 本用例只运行键鼠协议，阻止独立传输组件占用真实监听端口。
    env = dict(os.environ, HOME=str(work), XDG_CONFIG_HOME=str(work / "config"),
               XDG_STATE_HOME=str(work / "state"), XDG_RUNTIME_DIR=str(work), TMPDIR=str(work),
               XDG_SESSION_TYPE="x11", QT_QPA_PLATFORM="xcb", DESKSEND_LOCALSEND_CLI="/bin/true")
    env.pop("WAYLAND_DISPLAY", None)
    trace = work / "gdb.log"
    with trace.open("wb") as log:
        proc = subprocess.Popen(
            ["xvfb-run", "-a", "-s", "-screen 0 1024x768x24 -nolisten tcp", "gdb", "--batch", "--nx",
             "-x", str(commands), "--args", str(core), "server", "--new-instance", "--settings", str(config)],
            env=env, cwd=work, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        try:
            for cycle in range(1, 3):
                with connect(port, proc) as peer:
                    hello = read_packet(peer)
                    if len(hello) != 11 or hello[:7] != b"Synergy":
                        raise RuntimeError(f"意外的服务器握手 {hello!r}")
                    send_packet(peer, b"Synergy" + struct.pack(">HHI", 1, 0, 4) + b"peer")
                    if read_packet(peer) != b"QINF":
                        raise RuntimeError("已注册客户端没有收到 QINF")
                    send_packet(peer, b"DINF" + struct.pack(">7h", 0, 0, 800, 600, 0, 400, 300))
                    # DSOP 由 Server::adoptClient 后发送，确保不是在握手阶段断开。
                    while not read_packet(peer).startswith(b"DSOP"):
                        pass
                    before = destroyed.stat().st_size
                    peer.shutdown(socket.SHUT_WR)
                    while peer.recv(4096):
                        pass
                deadline = time.monotonic() + 4
                while destroyed.stat().st_size == before and time.monotonic() < deadline and proc.poll() is None:
                    time.sleep(0.025)
                if proc.poll() is not None:
                    raise RuntimeError("服务器意外退出")
                if destroyed.stat().st_size == before:
                    raise AssertionError(f"第 {cycle} 次已建立的连接断开后，运行中的服务器未析构 socket")
                print(f"PASS  第 {cycle} 次已建立的连接断开后析构 socket", flush=True)
        except Exception:
            print(trace.read_text(encoding="utf-8", errors="replace")[-6000:], flush=True)
            raise
        finally:
            # 仅结束本用例创建的独立进程组，包括 Xvfb、调试器和 core。
            try:
                os.killpg(proc.pid, signal.SIGTERM)
                proc.wait(timeout=5)
            except ProcessLookupError:
                pass
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid, signal.SIGKILL)
                proc.wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("core", type=Path, help="有函数符号的 Linux deskflow-core 路径")
    core = parser.parse_args().core.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="desksend-socket-test-") as temp:
        run(core, Path(temp))
