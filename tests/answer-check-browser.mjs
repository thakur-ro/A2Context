import assert from "node:assert/strict";

const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});
const [base] = process.argv.slice(2);
try {
  const page = await browser.newPage({viewport:{width:1100,height:900}});
  const feed = page.getByRole("region",{name:"Recommendations",exact:true});
  const name = "The reply disagreed with the application check in 2 conversations";
  await page.goto(base);
  await feed.getByRole("heading",{name}).waitFor();
  await feed.getByRole("button",{name:"Investigate",exact:true}).click();
  const answer = page.getByRole("region",{name:"Answer canvas"});
  await answer.getByRole("heading",{name:"Application result in the request"}).waitFor();
  await answer.getByRole("heading",{name:"Completed reply"}).waitFor();
  await answer.getByText("Captured text",{exact:true}).click();
  await answer.getByText(/can\/accept/).first().waitFor();
  assert.equal(new URL(page.url()).pathname,"/");

  await page.route("**/api/sidecar/chat-config*",route=>route.fulfill({json:{ambient:true,models:[]}}));
  await page.route("**/api/sidecar/ambient*",route=>route.fulfill({json:{briefs:[],state:"Watching"}}));
  await page.setViewportSize({width:390,height:844});
  await page.goto(base+"/?workflow=intake");
  const card = feed.locator("article").filter({has:page.getByRole("heading",{name})});
  await card.getByText("Supporting evidence",{exact:true}).click();
  await card.getByRole("heading",{name:"Application result in the request"}).waitFor();
  await card.getByText(/UTF-8 bytes/).first().waitFor();
  assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1));
} finally {
  await browser.close();
}
