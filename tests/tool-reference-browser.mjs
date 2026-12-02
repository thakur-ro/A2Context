import assert from "node:assert/strict";

const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const base = new URL(process.argv[2]);
const workflow = "handoff-desk";
const attr = (key,stringValue) => ({key,value:{stringValue}});
const result = {role:"tool",tool_call_id:"search",content:"Found a document"};
const invoke = {role:"assistant",tool_calls:[{id:"search",type:"function",function:{name:"search",arguments:"{}"}}]};
const responsesResult = {type:"function_call_output",call_id:"search",output:"Found a document"};
const spans = [{messages:[invoke,result]},{input:[responsesResult]}].map((body,i) => ({
  traceId:"f".repeat(31) + i,spanId:"c".repeat(16),name:"Chat",startTimeUnixNano:String(BigInt(Date.now())*1000000n),
  attributes:[attr("gen_ai.operation.name","chat"),attr("gen_ai.request.model","fixture"),
    attr("gen_ai.conversation.id","handoff-" + i),attr("a2context.request.body",JSON.stringify(body))],
}));
const deliveryWorkflow = "delivery-desk";
const deliveryTrace = "d".repeat(32);
const received = {...spans[0],traceId:deliveryTrace};
const started = BigInt(received.startTimeUnixNano);
const execution = {traceId:deliveryTrace,spanId:"e".repeat(16),name:"search",
  startTimeUnixNano:String(started-10n),endTimeUnixNano:String(started-5n),
  attributes:[attr("gen_ai.operation.name","execute_tool"),attr("gen_ai.tool.name","search"),
    attr("gen_ai.tool.call.id","search"),attr("gen_ai.tool.call.result",result.content),attr("gen_ai.conversation.id","handoff-0")]};
const deliveryQuestion = "Show tool delivery coverage";
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});
try {
  const ingest = await browser.newPage();
  const response = await ingest.request.post(new URL("/v1/traces",base).href,{data:{
    resourceSpans:[
      {resource:{attributes:[attr("service.name",workflow)]},scopeSpans:[{spans}]},
      {resource:{attributes:[attr("service.name",deliveryWorkflow)]},scopeSpans:[{spans:[execution,received]}]},
    ],
  }});
  assert.ok(response.ok());
  await ingest.close();
  for (const width of [390,1200]) {
    const page = await browser.newPage({viewport:{width,height:850}});
    await page.goto(new URL("/?workflow="+workflow,base).href);
    await page.getByText("A tool result refers to an invocation missing from the request",{exact:true}).first().waitFor();
    const input = page.getByRole("textbox",{name:"Question about workflow evidence"});
    const answer = page.getByRole("region",{name:"Answer canvas"});
    await input.fill("Show the tool reference score");
    await input.press("Enter");
    await answer.getByRole("heading",{name:"50% of assessable traces passed"}).waitFor();
    await answer.getByText("100% of known eligible traces assessed",{exact:true}).waitFor();
    await input.fill("Show call 1");
    await input.press("Enter");
    await answer.getByText("/input/0",{exact:true}).waitFor();
    await answer.getByText("Earlier invocations with this ID: 0",{exact:true}).waitFor();
    assert.equal(await answer.locator(".canvas-reference").getAttribute("data-trace"),"otlp:"+spans[1].traceId);
    await input.fill(deliveryQuestion);
    await input.press("Enter");
    await answer.getByRole("heading",{name:"No eligible executions"}).waitFor();
    await page.goto(new URL("/?workflow="+deliveryWorkflow,base).href);
    await input.fill(deliveryQuestion);
    await input.press("Enter");
    await answer.getByRole("heading",{name:"Exact receipts for 1 of 1 paired execution"}).waitFor();
    await answer.getByRole("button",{name:"Inspect receiving call"}).click();
    await answer.getByRole("heading",{name:"Tool result in the provider request · search"}).waitFor();
    await answer.getByText("/messages/1/content",{exact:true}).waitFor();
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.close();
  }
  const ambient = await browser.newPage({viewport:{width:390,height:850}});
  let modelRequests = 0;
  await ambient.route("**/api/sidecar/chat-config*", route => route.fulfill({json:{ambient:true,models:[]}}));
  await ambient.route("**/api/sidecar/ambient*", route => {
    if (route.request().method() === "POST") modelRequests++;
    return route.fulfill({json:{briefs:[],state:"Watching"}});
  });
  const askScore = async (scope, question = "Show the tool reference score") => {
    await ambient.goto(new URL("/?workflow="+scope,base).href);
    const input = ambient.getByRole("textbox",{name:"Ask the ambient analyst"});
    await input.fill(question);
    await input.press("Enter");
    return ambient.locator(".ambient-answers");
  };
  const answer = await askScore(workflow);
  await answer.getByRole("heading",{name:"50% of assessable traces passed"}).waitFor();
  await answer.getByText("100% of known eligible traces assessed",{exact:true}).waitFor();
  await answer.getByRole("button",{name:"Inspect call"}).click();
  await answer.getByText("/input/0",{exact:true}).waitFor();
  await answer.getByText("Earlier invocations with this ID: 0",{exact:true}).waitFor();
  assert.equal(await answer.locator("[data-trace]").getAttribute("data-trace"),"otlp:"+spans[1].traceId);
  assert.ok(await ambient.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  await (await askScore("empty-scope")).getByRole("heading",{name:"Insufficient evidence"}).waitFor();
  const delivery = await askScore(deliveryWorkflow, deliveryQuestion);
  await delivery.getByRole("heading",{name:"Exact receipts for 1 of 1 paired execution"}).waitFor();
  await delivery.getByRole("button",{name:"Inspect receiving call"}).click();
  await delivery.getByText("/messages/1/content",{exact:true}).waitFor();
  assert.equal(await delivery.locator("[data-trace]").getAttribute("data-trace"),"otlp:"+deliveryTrace);
  assert.equal(modelRequests,0);
  console.log("Verified scoped tool-reference scores and delivery receipts in both canvases, with zero model requests.");
} finally { await browser.close(); }
