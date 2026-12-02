import assert from "node:assert/strict";
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const [base,trace,call,mode,nextCall] = process.argv.slice(2);
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});
try {
  for (const width of [390,1200]) {
    const page = await browser.newPage({viewport:{width,height:850}});
    const continuation = mode === "empty-continuation";
    await page.goto(base + "/?workflow=policy-workflow&kind=" + (continuation ? "empty_completion" : "tool_choice"));
    const question = page.getByRole("textbox",{name:"Question about workflow evidence"});
    await question.fill("Show an example of " + (continuation ? "Empty completion" : "Tool choice mismatch"));
    await question.press("Enter");
    const answer = page.getByRole("region",{name:"Answer canvas"});
    if (mode === "parallel") {
      await answer.getByText("/parallel_tool_calls = false",{exact:true}).waitFor();
      await answer.getByText(/count · call-2 · .* · \/0\/parts\/1/).waitFor();
    } else if (continuation) {
      await answer.getByText("Empty turn in the next request",{exact:true}).waitFor();
      await answer.getByText("The next call returned a tool proposal.",{exact:true}).waitFor();
    } else {
      await answer.getByText("gen_ai.output.messages · /0/finish_reason = stop").waitFor();
    }
    await answer.getByRole("button",{name:"Inspect this call",exact:true}).click();
    const link = answer.locator(".canvas-reference");
    await link.waitFor({state:"attached"});
    assert.equal(await link.getAttribute("data-trace"),trace);
    assert.equal(await link.getAttribute("data-call"),call);
    if (continuation) {
      await question.fill("Show an example of Empty completion");
      await question.press("Enter");
      await answer.getByRole("button",{name:"Inspect the next call",exact:true}).click();
      await link.waitFor({state:"attached"});
      assert.equal(await link.getAttribute("data-trace"),trace);
      assert.equal(await link.getAttribute("data-call"),nextCall);
    }
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.close();
  }
} finally {
  await browser.close();
}
