import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const [base,id,planPath] = process.argv.slice(2);
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});
try {
  for (const width of [390,1200]) {
    const page = await browser.newPage({viewport:{width,height:860}});
    await page.goto(base + "/?workflow=policy-workflow&recommendation=" + id);
    const evidence = page.getByRole("region",{name:"Answer canvas"});
    await evidence.getByText("Error: no matching record",{exact:true}).first().waitFor();
    if (planPath) {
      await page.getByRole("button",{name:"What should I test next?"}).click();
      await evidence.getByText("Where did record come from?",{exact:true}).waitFor();
      const download = page.waitForEvent("download");
      await evidence.getByRole("button",{name:"Download comparison"}).click();
      const file = await download;
      const bundle = JSON.parse(await readFile(await file.path(),"utf8"));
      assert.deepEqual(bundle,await (await page.request.get(base+planPath)).json());
    } else {
      await evidence.getByText("/messages/4/content",{exact:true}).waitFor();
    }
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.close();
  }
} finally { await browser.close(); }
