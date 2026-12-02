import assert from "node:assert/strict";
const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const [base,id] = process.argv.slice(2);
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});
try {
  for (const width of [390,1200]) {
    const page = await browser.newPage({viewport:{width,height:850}});
    await page.goto(base + "/?workflow=policy-workflow&recommendation=" + id);
    await page.getByText("Cited passage 2",{exact:true}).first().waitFor();
    await page.getByText("Matching passage 1",{exact:true}).first().waitFor();
    await page.getByText("A different collection held the painting.",{exact:true}).first().waitFor();
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.close();
  }
} finally {await browser.close();}
