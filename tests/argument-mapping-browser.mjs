import assert from "node:assert/strict";
const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const [base,id] = process.argv.slice(2);
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});
try {
  for (const width of [390,1200]) {
    const page = await browser.newPage({viewport:{width,height:850}});
    await page.goto(base + "/?workflow=policy-workflow&recommendation=" + id);
    await page.getByText("1 for North West",{exact:true}).first().waitFor();
    await page.getByText("North West",{exact:true}).first().waitFor();
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.goto(base + "/?workflow=policy-workflow&kind=argument_mapping");
    const input = page.getByRole("textbox",{name:"Question about workflow evidence"});
    await input.fill("Show an example of proposed code differs from tool documentation");
    await input.press("Enter");
    await page.getByRole("region",{name:"Answer canvas"}).getByText("1 for North West",{exact:true}).first().waitFor();
    await page.close();
  }
} finally {await browser.close();}
