import assert from "node:assert/strict";

const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});
const base = new URL(process.argv[2]);

try {
  for (const width of [390,1200]) {
    const page = await browser.newPage({viewport:{width,height:850},locale:"en-US"});
    if (width === 390) {
      await page.route("**/api/sidecar/chat-config*",route => route.fulfill({json:{ambient:true,models:[]}}));
      await page.route("**/api/sidecar/ambient*",route => route.fulfill({json:{briefs:[],state:"Watching"}}));
    }
    await page.goto(base.href);
    const feed = page.getByRole("region",{name:"Recommendations",exact:true});
    const heading = feed.getByRole("heading",{name:"The serving runtime shortened the prompt"});
    await heading.waitFor();
    const card = feed.locator(width === 390 ? "article.card" : "a2ui-card").filter({has:page.getByRole("heading",{name:"The serving runtime shortened the prompt"})});
    await card.getByText("The runtime processed 2,050 of 6,142 rendered prompt tokens on this call. The reply also reached its length limit.",{exact:true}).waitFor();
    if (width === 390) await card.locator("summary").filter({hasText:"Supporting evidence"}).click();
    else await card.getByRole("button",{name:"Investigate",exact:true}).click();
    const evidence = width === 390 ? card : page.getByRole("region",{name:"Answer canvas"});
    await evidence.getByText("6,142 rendered · 2,050 processed",{exact:true}).waitFor();
    await evidence.getByText(/1111111111111111 · a2context\.request\.body/).waitFor();
    await evidence.getByText(/1111111111111111 · a2context\.runtime\.prompt/).waitFor();
    await evidence.getByText("1111111111111111 · gen_ai.response.finish_reasons /0 = length",{exact:true}).waitFor();
    assert.equal(page.url(),base.href);
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.close();
  }
} finally {
  await browser.close();
}
