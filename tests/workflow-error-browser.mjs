import assert from "node:assert/strict";

const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const [base, root, call, mode] = process.argv.slice(2);
const inference = mode === "inference";
const heading = inference ? "The workflow ended with an error after a failed model call" :
  "The workflow reported an error after a model response";
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});

try {
  for (const width of [1360,390]) {
    const page = await browser.newPage({viewport:{width,height:860}});
    await page.goto(`${base}/?workflow=policy-workflow`);
    const feed = page.getByRole("region",{name:"Recommendations",exact:true});
    const card = feed.locator("a2ui-card").filter({has:page.getByRole("heading",{name:heading,exact:true})});
    await card.getByRole("button",{name:"Investigate",exact:true}).click({timeout:12000});
    const canvas = page.getByRole("region",{name:"Answer canvas"});
    await canvas.getByText("Enclosing workflow status",{exact:true}).waitFor();
    await canvas.getByText(`${root} · status.code = ERROR`,{exact:true}).waitFor();
    await canvas.getByText(inference ? "ModelHTTPError" : "ResponseFormattingError",{exact:true}).waitFor();
    await canvas.getByText("Application reply capture unavailable",{exact:true}).waitFor();
    if (inference) {
      await canvas.getByText(`${call} · a2context.request.body`,{exact:true}).waitFor();
      await canvas.getByText(`${call} · status.code = ERROR`,{exact:true}).waitFor();
    } else {
      await canvas.getByText("Last recorded model response",{exact:true}).waitFor();
      await canvas.getByText(new RegExp(`^${call} · `)).waitFor();
    }
    await canvas.getByRole("button",{name:"Inspect this call",exact:true}).click();
    const reference = canvas.locator(".canvas-reference");
    await reference.waitFor({state:"attached"});
    assert.equal(await reference.getAttribute("data-call"),call);
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.close();
  }
} finally {
  await browser.close();
}
