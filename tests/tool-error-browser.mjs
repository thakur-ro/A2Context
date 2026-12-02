import assert from "node:assert/strict";

const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});
const base = process.argv[2];
try {
  for (const width of [390, 1200]) {
    const page = await browser.newPage({viewport:{width,height:850}});
    const bound = process.argv[3] === "integer-bound";
    const filters = "?workflow=policy-workflow&kind=" + (bound ? "tool_argument_bound" : "tool_error");
    const [card] = (await (await page.request.get(base + "/api/sidecar/findings" + filters)).json()).rows;
    const {detail,trace_id,call_id} = card.evidence;
    const links = bound ? [["Inspect this call", call_id], ["Inspect failed execution", detail.linked_failure.call]] : [["Inspect tool execution",call_id]];
    if (detail.following) links.push(["Inspect model call",detail.following.call]);
    if (process.argv[3] === "propagation") links.push(["Inspect the delegate’s model call",detail.propagation.model_span]);
    if (detail.contract_difference) links.push(["Inspect originating model call",detail.contract_difference.proposal_call]);
    if (detail.undeclared_arguments) links.push(["Inspect originating model call",detail.undeclared_arguments.proposal_call]);
    if (process.argv[3] === "recovery") links.push(["Inspect follow-up execution",detail.recovery.execution.call],
      ["Inspect final model request",detail.recovery.delivery.call]);
    for (const [button, call] of links) {
      await page.goto(base + "/" + filters);
      if (bound) {
        await page.getByRole("region",{name:"Recommendations",exact:true}).getByRole("button",{name:"Investigate",exact:true}).first().click();
      } else {
        const question = page.getByRole("textbox",{name:"Question about workflow evidence"});
        await question.fill("Show an example of Tool execution error");
        await question.press("Enter");
      }
      const answer = page.getByRole("region",{name:"Answer canvas"});
      if (!bound) await answer.getByText(detail.following?.pointer || "gen_ai.output.messages[0].finish_reason = length", {exact:false}).first().waitFor({timeout:5000});
      if (process.argv[3] === "closed-arguments") {
        await answer.getByText("priority, warehouse",{exact:true}).waitFor();
        await answer.getByText("/tools/0/function/parameters/additionalProperties = false",{exact:true}).waitFor();
      }
      if (process.argv[3] === "integer-bound") {
        await answer.getByText("/page~1limit = 9007199254740993",{exact:true}).waitFor();
        await answer.getByText("/tools/0/function/parameters/properties/page~1limit/maximum = 9007199254740992",{exact:true}).waitFor();
      }
      if (detail.propagation?.last_tool_response) {
        await answer.getByText(detail.propagation.last_tool_response.excerpt, {exact:true}).first().waitFor();
      }
      if (detail.following?.history_match) {
        await answer.getByText("Different invocation IDs",{exact:true}).waitFor();
        await answer.getByText(detail.child_errors[0].span,{exact:false}).first().waitFor();
      }
      if (detail.following?.exception) {
        await answer.getByText("Matching tool exception",{exact:true}).waitFor();
        await answer.getByText(detail.following.exception.type,{exact:true}).waitFor();
      }
      if (process.argv[3] === "grouped-followups") {
        await answer.getByText("Follow-up across these failures",{exact:true}).waitFor();
        await answer.getByText("8 executions with model follow-up unverified",{exact:true}).waitFor();
      }
      if (process.argv[3] === "recovery") {
        await answer.getByText("Recorded application reply",{exact:true}).waitFor();
        await answer.getByText("The application returned the final model reply.",{exact:true}).waitFor();
      }
      await answer.getByRole("button",{name:button,exact:true}).click();
      const reference = answer.locator(".canvas-reference");
      await reference.waitFor({state:"attached"});
      assert.equal(await reference.getAttribute("data-trace"),trace_id);
      assert.equal(await reference.getAttribute("data-call"),call);
      if (process.argv[3] === "propagation") {
        await answer.getByText("Conversation " + (call === call_id ? "order" : "ledger"),{exact:false}).first().waitFor();
      }
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    }
    await page.close();
  }
} finally {
  await browser.close();
}
