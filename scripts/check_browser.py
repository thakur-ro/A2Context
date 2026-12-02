"""Exercise the dashboard with disposable sidecars and saved measurements."""
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

from check_sidecar import ROOT, check_failed_inference_boundary, check_repeated_dialogue, check_workflow_error, server


def main():
    binary = ROOT / "target/debug/a2context"
    with TemporaryDirectory() as tmp:
        check_repeated_dialogue(binary, Path(tmp), browser=True)
        check_workflow_error(binary, Path(tmp), browser=True)
        check_failed_inference_boundary(binary, Path(tmp), browser=True)
    for suite in ("sidecar_search_results.py", "sidecar_tool_choice.py", "sidecar_newer_record.py", "sidecar_repeated_tool_error.py", "sidecar_citation_passages.py", "sidecar_catalog_order.py", "sidecar_answer_fields.py", "sidecar_retrieval_order.py", "sidecar_sqlite_proposals.py", "sidecar_argument_mappings.py", "sidecar_argument_examples.py", "sidecar_proposal_followup.py", "sidecar_tool_errors.py", "sidecar_context_claims.py", "sidecar_shared_identifiers.py", "sidecar_shared_passages.py"):
        subprocess.run([sys.executable, ROOT / "tests" / suite, binary, "--browser"], check=True)
    with TemporaryDirectory() as tmp, server(binary, Path(tmp) / "onboarding.sqlite") as base:
        subprocess.run(["node", ROOT / "tests/onboarding-browser.mjs", base], check=True)
    with server(binary, None) as base:
        subprocess.run(["node", ROOT / "tests/exchange-a2ui-browser.mjs", base], check=True)
        subprocess.run(["node", ROOT / "tests/ambient-cards-browser.mjs", base], check=True)
    with TemporaryDirectory() as tmp, server(binary, Path(tmp) / "tool-reference.sqlite", "--capture-content") as base:
        subprocess.run(["node", ROOT / "tests/tool-reference-browser.mjs", base], check=True)
    subprocess.run([sys.executable, ROOT / "tests/sidecar_prompt_processing.py", binary, "--browser"], check=True)
    subprocess.run([sys.executable, ROOT / "tests/sidecar_answer_check.py", binary, "--browser"], check=True)


if __name__ == "__main__":
    main()
