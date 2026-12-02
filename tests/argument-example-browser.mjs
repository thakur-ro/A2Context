import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const [base,id] = process.argv.slice(2);
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});
try {
  for (const width of [390,1200]) {
    const page = await browser.newPage({viewport:{width,height:850}});
    await page.goto(base + "/?workflow=policy-workflow&recommendation=" + id);
    const button = page.getByRole("button",{name:"Download replay plan for catalog/id~key"});
    const [download] = await Promise.all([page.waitForEvent("download"),button.click()]);
    const plan = JSON.parse(await readFile(await download.path(),"utf8"));
    assert.equal(plan.case.samples,3);
    assert.equal(plan.case.match_rule.pointers[0],"/catalog~1id~0key");
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.close();
  }
} finally {await browser.close();}
