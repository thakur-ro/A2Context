import assert from "node:assert/strict";
const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const [base, id] = process.argv.slice(2);
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});
try {
  for (const width of [390, 1200]) {
    const page = await browser.newPage({viewport:{width, height:860}});
    await page.goto(base + "/?workflow=policy-workflow&recommendation=" + id);
    const canvas = page.getByRole("region", {name:"Answer canvas"});
    for (const label of ["North/7", "North/1", "Seen in the earlier conversation"]) {
      await canvas.getByText(label, {exact:true}).waitFor();
    }
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await canvas.getByRole("button", {name:"Inspect earlier input"}).click();
    await canvas.getByText("Give the North temperature for 2025-03-07.", {exact:false}).first().waitFor();
    await page.close();
  }
} finally {
  await browser.close();
}
