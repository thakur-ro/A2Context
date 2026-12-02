import assert from "node:assert/strict";

const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});
const [base, trace, call] = process.argv.slice(2);
try {
  for (const width of [390, 1200]) {
    const page = await browser.newPage({viewport:{width,height:850}});
    await page.goto(base + "/?workflow=policy-workflow&user=alice");
    await page.getByRole("button",{name:"Check empty searches",exact:true}).click({timeout:6000});
    const answer = page.getByRole("region",{name:"Answer canvas"});
    await answer.getByText("1 of 2 measured search calls returned no documents",{exact:true}).waitFor({timeout:5000});
    await answer.getByRole("button",{name:"Inspect search",exact:true}).click();
    const ref = answer.locator(".canvas-reference");
    await ref.waitFor({state:"attached",timeout:5000});
    assert.equal(await ref.getAttribute("data-trace"), trace);
    assert.equal(await ref.getAttribute("data-call"), call);
    await answer.getByText("The retriever reported 0 documents.",{exact:true}).waitFor();
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.close();
  }
} finally {
  await browser.close();
}
