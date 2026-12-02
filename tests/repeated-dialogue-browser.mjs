import assert from "node:assert/strict";

const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});
try {
  const page = await browser.newPage();
  await page.goto(process.argv[2] + "/?workflow=policy-workflow");
  const question = page.getByRole("textbox",{name:"Question about workflow evidence"});
  await question.waitFor();
  assert.equal(await page.getByText(/The same dialogue appears/).count(),0);
  await question.fill("Which messages were repeated?");
  await question.press("Enter");
  const answer = page.getByRole("region",{name:"Answer canvas"});
  await answer.getByText(/Matching text.*Use my new address/).waitFor();
  await answer.getByText("Message 1, part 1",{exact:true}).waitFor();
  await answer.getByText("Message 3, part 1",{exact:true}).waitFor();
} finally {
  await browser.close();
}
