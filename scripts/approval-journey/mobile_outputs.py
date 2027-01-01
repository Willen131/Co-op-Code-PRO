"""Check mobile output sharing with a real Git checkout, server restart and DPoP client."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import subprocess
import tempfile

from mobile_gateway import Phone, gateway
from run import ROOT, request, seed

FILES = "/api/mobile/files"


def git(repo, *args):
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("GIT_")}
    env.update(USERPROFILE=str(repo), HOME=str(repo), GIT_CONFIG_NOSYSTEM="1",
               GIT_CONFIG_GLOBAL=os.devnull)
    subprocess.run(["git", *args], cwd=repo, check=True, timeout=30, env=env)


def fixture(repo):
    repo.mkdir()
    git(repo, "init", "--quiet", "--template=", "-b", "main")
    (repo / ".github").mkdir()
    (repo / ".github/output.md").write_bytes(b"output\n")
    (repo / ".gitignore").write_bytes(b".env\n")
    (repo / ".env").write_bytes(b"private\n")
    (repo / "输出 file.txt").write_bytes(b"text\n" * 225000)
    git(repo, "add", ".github/output.md", ".gitignore", "输出 file.txt")
    git(repo, "-c", "user.name=Journey", "-c", "user.email=test@example.invalid",
        "commit", "-qm", "base")


def checkout(desktop):
    with desktop.socket() as ws:
        launched = request(ws, "orchestration.launchThread", commandId="new-checkout",
                           threadId="thr_checkout", projectId="proj_journey", title="Checkout",
                           modelSelection=dict(instanceId="codex", model="gpt-6-astra"),
                           runtimeMode="approval-required", interactionMode="default",
                           workspaceStrategy=dict(type="worktree", baseRef="HEAD"))
    return Path(launched["projection"]["thread"]["worktreePath"])


def raw(phone, action, **args):
    return phone.desktop.raw_http(FILES, dict(action=action, **args), phone.headers("POST", FILES))


def check_file(phone, file):
    located = phone.http(FILES, dict(action="locate", path=str(file)))
    assert not located["directory"] and located["path"].endswith(file.name)
    target = dict(root=located["root"], path=located["path"])
    data = file.read_bytes()
    if len(data) > 1024 * 1024:
        meta = phone.http(FILES, dict(action="stat", **target))
        assert meta["size"] == len(data)
        offset = 1024 * 1024
        status, chunk = raw(phone, "chunk", offset=offset, length=256 * 1024,
                            revision=meta["revision"], **target)
        assert status == 200 and chunk == data[offset:] and chunk
    else:
        status, body = raw(phone, "read", **target)
        assert status == 200 and body == data and body


def check_outputs(phone, project, worktree, outside):
    entries = phone.http(FILES, dict(action="roots"))["entries"]
    assert len(entries) == 2 and {Path(r["name"]) for r in entries} == {project, worktree}, entries
    with ThreadPoolExecutor(max_workers=3) as pool:
        outputs = [base / name for base in (project, worktree)
                   for name in (".gitignore", ".github/output.md", "输出 file.txt")]
        list(pool.map(lambda file: check_file(phone, file), outputs))
    for name in (".env", ".git/config"):
        status, body = raw(phone, "locate", path=str(project / name))
        assert status == 404 and json.loads(body) == {"code": "blocked_private_file"}
    denied = raw(phone, "locate", path=str(outside))
    assert denied == raw(phone, "locate", path=str(outside / "absent"))
    assert denied[0] == 404 and json.loads(denied[1]) == {"code": "outside_shared_roots"}


def exercise(server, sandbox):
    home, project, outside = sandbox / "home", sandbox / "main project", sandbox / "extra"
    home.mkdir()
    outside.mkdir()
    fixture(project)
    with gateway(server, home, with_git=True) as desktop:
        phone = Phone(desktop)
        assert phone.http(FILES, dict(action="roots")) == {"entries": []}
        seed(f"ws://{desktop.address}/ws?orchestrationProtocol=2", desktop.token, project, "D")
        check_file(phone, project / ".gitignore")
        worktree = checkout(desktop)
        assert worktree.resolve(strict=True).is_relative_to(home / "worktrees")
        (worktree / ".github/output.md").write_bytes(b"checkout\n")
        desktop.command("project", path=None)
        check_outputs(phone, project, worktree, outside)
        print("PASS registered project, managed worktree, parallel reads, chunk and private files")
    with gateway(server, home, restart=True, with_git=True) as desktop:
        phone = Phone(desktop)
        check_outputs(phone, project, worktree, outside)
        desktop.command("fileMode", mode="folders")
        desktop.command("addFolder", path=str(outside))
        assert len(phone.http(FILES, dict(action="roots"))["entries"]) == 3
        assert phone.http(FILES, dict(action="locate", path=str(outside)))["directory"]
        desktop.command("removeFolder", path=str(outside))
        check_outputs(phone, project, worktree, outside)
        desktop.command("fileMode", mode="project")
        (worktree / ".github/output.md").write_bytes((project / ".github/output.md").read_bytes())
        git(project, "worktree", "remove", str(worktree))
        assert len(phone.http(FILES, dict(action="roots"))["entries"]) == 1
        assert raw(phone, "locate", path=str(worktree))[0] == 404
        print("PASS restart without ChatView, folder grants and worktree cleanup")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--home-dir", required=True, type=Path)
    args = parser.parse_args()
    if not __debug__ or not args.home_dir.resolve().is_relative_to(ROOT / ".tmp"):
        parser.error("Use assertions and a workspace .tmp directory")
    args.home_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.home_dir, prefix="outputs-") as folder:
        exercise(args.server.resolve(strict=True), Path(folder).resolve())
