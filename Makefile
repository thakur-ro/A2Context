IMAGE ?= a2context:local
AMBIENT_IMAGE ?= a2context-ambient:local
PYTHON ?= python3
SDK_OPTION = $(if $(SDK_PYTHON),--sdk-python "$(SDK_PYTHON)")

.PHONY: demo check check-sidecar check-bundles check-release check-ui image verify-image ambient-image verify-ambient-image

demo:
	cargo run --locked -- demo

check: check-sidecar
	$(PYTHON) tests/ambient_analyst.py
	$(PYTHON) scripts/check_doc_links.py
	cargo fmt --all --check
	cargo clippy --locked --all-targets -- -D warnings
	cargo test --locked
	@for file in ui/*.js; do node --check "$$file" || exit 1; done
	node --test tests/*.test.mjs

check-sidecar:
	cargo build --locked
	$(PYTHON) scripts/check_sidecar.py --binary target/debug/a2context $(SDK_OPTION)
	$(PYTHON) tests/check_exchange_demo.py target/debug/a2context
	$(PYTHON) tests/sidecar_tool_choice.py target/debug/a2context
	$(PYTHON) tests/sidecar_tool_errors.py target/debug/a2context $(SDK_OPTION)
	$(PYTHON) tests/sidecar_tool_dispatch_limit.py target/debug/a2context
	$(PYTHON) tests/sidecar_tool_arguments.py target/debug/a2context
	$(PYTHON) tests/sidecar_tool_reference_score.py target/debug/a2context
	$(PYTHON) tests/sidecar_tool_delivery.py target/debug/a2context
	$(PYTHON) tests/sidecar_prompt_processing.py target/debug/a2context
	$(PYTHON) tests/sidecar_search_results.py target/debug/a2context
	$(PYTHON) tests/sidecar_context_claims.py target/debug/a2context
	$(PYTHON) tests/sidecar_retrieval_order.py target/debug/a2context
	$(PYTHON) tests/sidecar_retrieval_expansion.py target/debug/a2context
	$(PYTHON) tests/sidecar_tool_order.py target/debug/a2context
	$(PYTHON) tests/sidecar_follow_through.py target/debug/a2context
	$(PYTHON) tests/sidecar_value_edits.py target/debug/a2context
	$(PYTHON) tests/sidecar_received_quantity.py target/debug/a2context
	$(PYTHON) tests/sidecar_sqlite_proposals.py target/debug/a2context
	$(PYTHON) tests/sidecar_argument_mappings.py target/debug/a2context
	$(PYTHON) tests/sidecar_argument_examples.py target/debug/a2context
	$(PYTHON) tests/sidecar_proposal_followup.py target/debug/a2context
	$(PYTHON) tests/sidecar_shared_identifiers.py target/debug/a2context
	$(PYTHON) tests/sidecar_answer_fields.py target/debug/a2context
	$(PYTHON) tests/sidecar_scoped_observations.py target/debug/a2context
	$(PYTHON) tests/sidecar_answer_check.py target/debug/a2context
	$(PYTHON) tests/sidecar_newer_record.py target/debug/a2context
	$(PYTHON) tests/sidecar_retrieval_slots.py target/debug/a2context
	$(PYTHON) tests/sidecar_shared_passages.py target/debug/a2context
	$(PYTHON) tests/sidecar_catalog_edits.py target/debug/a2context
	$(PYTHON) tests/sidecar_repeated_tool_error.py target/debug/a2context
	$(PYTHON) tests/sidecar_citation_passages.py target/debug/a2context
	$(PYTHON) tests/sidecar_catalog_order.py target/debug/a2context
	$(PYTHON) tests/sidecar_source_gaps.py target/debug/a2context
	$(PYTHON) tests/sidecar_source_history.py target/debug/a2context

check-bundles:
	npm ci --prefix ui/mcp-app --no-audit --no-fund
	npm run check --prefix ui/mcp-app
	npm ci --prefix ui/a2ui --no-audit --no-fund
	npm run check --prefix ui/a2ui

check-release: SDK_PYTHON ?= $(PYTHON)
check-release: check check-ui check-bundles verify-image verify-ambient-image
	RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps
	cargo package --locked

check-ui:
	cargo build --locked
	$(PYTHON) scripts/check_browser.py

image:
	docker build -t "$(IMAGE)" .

verify-image: image
	$(PYTHON) scripts/check_image.py --image "$(IMAGE)"

ambient-image:
	docker build -f integrations/ambient/Dockerfile -t "$(AMBIENT_IMAGE)" .

verify-ambient-image: image ambient-image
	$(PYTHON) scripts/check_ambient_image.py --receiver "$(IMAGE)" --companion "$(AMBIENT_IMAGE)"
