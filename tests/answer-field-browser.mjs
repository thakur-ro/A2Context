import assert from "node:assert/strict";

const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const [base, group, trace, call] = process.argv.slice(2);
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});
try {
  for (const width of [390, 1250]) {
    const page = await browser.newPage({viewport:{width,height:900}});
    const params = new URLSearchParams({workflow:"policy-workflow"});
    if (group) params.set("recommendation",group);
    await page.goto(base + "/?" + params);
    if (group) {
      const canvas = page.getByRole("region",{name:"Answer canvas"});
      for (const label of ["What the user asked for","Where the reply occurs","Area = 84 m²","Requested field in that record","What to check"]) {
        await canvas.getByText(label,{exact:true}).first().waitFor();
      }
      await canvas.getByRole("button",{name:"Inspect model call"}).click();
      await canvas.locator(`[data-trace="${trace}"][data-call="${call}"]`).waitFor();
    } else {
      await page.getByRole("heading",{name:"The replies are missing"}).waitFor();
      await page.getByText("For streaming, record the assembled response.",{exact:false}).waitFor();
    }
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.close();
  }
} finally {
  await browser.close();
}
