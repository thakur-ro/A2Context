import assert from "node:assert/strict";
const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const [base,id,mode] = process.argv.slice(2);
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});
try {
  for (const width of [390,1200]) {
    const page = await browser.newPage({viewport:{width,height:850}});
    await page.goto(base + "/?workflow=policy-workflow" + (mode === "document-change" ? "" : "&recommendation=" + id));
    if (mode === "document-change") {
      const answer = page.getByRole("region",{name:"Answer canvas"});
      const input = page.getByRole("textbox",{name:"Question about workflow evidence"});
      await input.fill(`Read conversation "${id}"`);
      await input.press("Enter");
      await answer.getByText("Call 2",{exact:true}).waitFor({timeout:5000});
      await input.fill("Show call 2");
      await input.press("Enter");
      await answer.getByText("Captured call 2",{exact:true}).waitFor({timeout:5000});
      await page.getByText("Changed before delivery · city-0",{exact:true}).waitFor();
      await page.getByText("Vérification required.",{exact:true}).waitFor();
      await page.getByText("Provider request · /messages/0/content · UTF-8 bytes 8–8",{exact:true}).waitFor();
      await page.getByText("No text in this range",{exact:true}).waitFor();
    } else if (["passages", "omission"].includes(mode)) {
      const label = mode === "omission" ? "Withheld from the edited request" : "Position 2 → 1";
      await page.getByText(label,{exact:true}).waitFor();
      const marks = page.locator(".passage-order-quote mark");
      await marks.first().waitFor();
      assert.deepEqual(await marks.allTextContents(),["3","5"]);
    } else {
      await page.getByText("The same records in two orders",{exact:true}).first().waitFor();
      await page.getByText('Résumé {"city":"Lyon","population":"300"}',{exact:true}).first().waitFor();
    }
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.close();
  }
} finally {await browser.close();}
