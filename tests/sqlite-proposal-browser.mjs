import assert from "node:assert/strict";
const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const [base,id,alternative] = process.argv.slice(2);
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});
try {
  for (const width of [390,1200]) {
    const page = await browser.newPage({viewport:{width,height:850}});
    await page.goto(base + "/?workflow=policy-workflow&recommendation=" + id);
    const sql = alternative || "SELECT total FROM customers";
    await page.getByText(sql,{exact:true}).first().waitFor();
    if (alternative) await page.getByText("Query with the captured column spelling",{exact:true}).first().waitFor();
    await page.getByText("Tables declaring the column",{exact:true}).first().waitFor();
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.goto(base + "/?workflow=policy-workflow&kind=sqlite_column");
    const input = page.getByRole("textbox",{name:"Question about workflow evidence"});
    await input.fill("Show an example of unresolved SQLite column");
    await input.press("Enter");
    await page.getByRole("region",{name:"Answer canvas"}).getByText(sql,{exact:true}).first().waitFor();
    await page.close();
  }
} finally {await browser.close();}
