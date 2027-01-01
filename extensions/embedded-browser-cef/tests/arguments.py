"""Check sidecar argument rejection before opening a browser or creating a profile."""

import os
import subprocess
import sys
import tempfile


def check_arguments(binary):
    pipe = "--remote-debugging-pipe"
    invalid = [
        [],
        [pipe, pipe],
        [pipe, "--remote-debugging-port=9222"],
        [pipe, "--no-sandbox"],
        [pipe, "--host-pid=0"],
        [pipe, "--host-pid", "1", "--host-pid=2"],
        [pipe, "--adapter-luid=0:0", "--adapter-luid", "1:-1"],
        [pipe, "--cdp-in-handle"],
        [pipe, "--cdp-in-handle=0x"],
        [pipe, "--cdp-out-handle=-1"],
        [pipe, "--cdp-in-handle=0", "--cdp-out-handle=0"],
        [pipe, "--cdp-in-handle=0", "--cdp-in-handle", "0"],
        [pipe, "--texture-handle=0x1G"],
        ["--coop-control-pipe=../invalid"],
        [pipe, "--coop-control-pipe=1-2"],
    ]
    with tempfile.TemporaryDirectory(prefix="coop-cef-args-") as root:
        env = dict(os.environ, TMPDIR=root, TEMP=root, TMP=root)
        for args in invalid:
            result = subprocess.run(
                [binary, *args], cwd=root, env=env, input=b"", capture_output=True, timeout=5
            )
            if result.returncode != 2:
                raise AssertionError((args, result.returncode, result.stderr))


if __name__ == "__main__":
    check_arguments(os.path.abspath(sys.argv[1]))
