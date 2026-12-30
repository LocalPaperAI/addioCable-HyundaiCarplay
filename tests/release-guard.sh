#!/bin/sh
# Run the workflow's actual release guard; no checkout, build or publish commands.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
python3 - "$root/.github/workflows/release.yml" "${TEST_SHELL:-/bin/sh}" <<'PY'
from pathlib import Path
import os
import subprocess
import sys
import textwrap

workflow = Path(sys.argv[1]).read_text(encoding="utf-8")
shell = sys.argv[2]


def between(start, end):
    """Extract one shell block from the real workflow, failing on layout drift."""
    assert workflow.count(start) == 1, start
    assert workflow.count(end) == 1, end
    first = workflow.index(start) + len(start)
    last = workflow.index(end, first)
    return textwrap.dedent(workflow[first:last]), last


guard, guard_end = between(
    "          . ./third_party/ioniqapp.env\n",
    "          git init /tmp/ioniqApp-src\n",
)
guard = guard.replace("${{ github.ref_type }}", "$REF_TYPE")
guard = guard.replace("${{ github.ref_name }}", "$REF_NAME")
assert "${{" not in guard, "unexpected Actions expression in guard"
assert guard_end < workflow.index("          ./scripts/make-aio.sh "), "guard must precede AIO packaging"
publication, _ = between('          pre=""\n', '          gh release create "$REL_TAG"')
publication = 'pre=""\n' + publication + '\nprintf "%s" "$pre"\n'


def invoke(source, **values):
    return subprocess.run([shell, "-c", source], env=dict(os.environ, **values),
                          capture_output=True, text=True, check=False)


versions = ("", "-beta1", "-rc1", "-alpha1", "-preview1")
checks = 0
for release_suffix in versions:
    tag = "v1.2.106" + release_suffix
    published = invoke(publication, REL_TAG=tag)
    assert published.returncode == 0, published.stderr
    assert published.stdout == ("--prerelease" if release_suffix else ""), tag
    for tools_suffix in versions:
        tools = "v2.9.0" + tools_suffix
        result = invoke(guard + '\nprintf "PACKAGING_REACHED\\n"\n',
                        REF_TYPE="tag", REF_NAME=tag, IONIQAPP_VERSION=tools)
        blocked = not release_suffix and bool(tools_suffix)
        assert result.returncode == (1 if blocked else 0), (tag, tools, result)
        if blocked:
            assert "PACKAGING_REACHED" not in result.stdout, (tag, tools)
            assert "cannot bundle pre-release IONIQ Tools" in result.stderr, result.stderr
        else:
            assert result.stdout == "PACKAGING_REACHED\n", (tag, tools, result.stdout)
        checks += 1

# Manual branch builds do not publish releases and must remain buildable.
for branch in ("main", "v1.2.106"):
    result = invoke(guard + '\nprintf "PACKAGING_REACHED\\n"\n',
                    REF_TYPE="branch", REF_NAME=branch, IONIQAPP_VERSION="v2.9.0-beta1")
    assert result.returncode == 0 and result.stdout == "PACKAGING_REACHED\n", result
    checks += 1
print(f"PASS release guard: {checks} build cases, publication classification, and pre-packaging refusal")
PY
