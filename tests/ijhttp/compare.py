"""Compares what reqtuitui and ijhttp did with the same fixture: the requests the server
received, in order, and whether each run passed.

Usage: python3 compare.py OUT_DIR FIXTURE...
OUT_DIR holds, per fixture and runner, <runner>-<fixture>.jsonl (the server's log) and
<runner>-<fixture>.exit (the runner's exit status).
"""

import difflib
import pathlib
import sys

RUNNERS = ("reqtuitui", "ijhttp")


def read(out, runner, fixture, suffix):
    return (out / f"{runner}-{fixture}.{suffix}").read_text(encoding="utf-8")


def compare(out, fixture):
    """The differences for `fixture`, as lines; none if both runners did the same."""
    ours, theirs = (read(out, r, fixture, "jsonl").splitlines() for r in RUNNERS)
    if not ours and not theirs:
        return ["the server received nothing from either runner"]
    problems = list(
        difflib.unified_diff(theirs, ours, "ijhttp", "reqtuitui", lineterm="")
    )
    passed = {r: read(out, r, fixture, "exit").strip() == "0" for r in RUNNERS}
    if passed["reqtuitui"] != passed["ijhttp"]:
        problems.append(f"passed: reqtuitui {passed['reqtuitui']}, ijhttp {passed['ijhttp']}")
    return problems


def main():
    out, fixtures = pathlib.Path(sys.argv[1]), sys.argv[2:]
    failed = False
    for fixture in fixtures:
        problems = compare(out, fixture)
        print(f"{fixture}: {'differs' if problems else 'same'}")
        for line in problems:
            print(f"  {line}")
        failed = failed or bool(problems)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
