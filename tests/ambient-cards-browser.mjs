import assert from "node:assert/strict";

const {chromium} = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const browser = await chromium.launch({executablePath:process.env.CHROME_BINARY});
const [base] = process.argv.slice(2);

try {
  const page = await browser.newPage({viewport:{width:390,height:844}});
  const question = "Which searches should we inspect?";
  const brief = {workflow:"search-fixture",trace:"search-retry",status:"investigate",updated:1,title:"Check why the product searches are empty",
    body:"The recorded replies asked shoppers to retry the same product search.",questions:[question],
    evidence:[{kind:"search totals",counts:{empty:2,nonempty:0,unknown:0},examples:[]}],observations:[]};
  const quiet = {...brief,workflow:"quiet-fixture",status:"quiet",title:"No recommendation from this sample",questions:[]};
  const pending = "pending-fixture";
  const recurring = "recurrence-fixture";
  const repeated = {...brief,workflow:recurring,trace:"repeat-6",updated:6,occurrence_count:6};
  const firstRepeat = {...repeated,trace:"repeat-1",updated:1,title:"The first occurrence"};
  const sourceGap = {...brief,workflow:"source-gap-fixture",trace:"shipment",updated:3,
    title:"Check whether the model needed shipment 142",questions:[],
    observations:["The exact record was absent from 2 captured provider requests."],
    evidence:[{kind:"source gap",trace:"shipment",record:{
      id:"shipments/142",version:"archive-v1",field:"depot",value:"Dublin",text:'{"depot":"Dublin"}',
    },requests:[{span_id:"first",field:"a2context.request.body"},{span_id:"second",field:"a2context.request.body"}],
    excerpts:[{role:"application_response",label:"Application reply excerpt",excerpt:"The depot for shipment 142 is unavailable.",
      location:{span_id:"app",field:"a2context.application.response"}}]}]};
  const failed = "failed-fixture";
  const unverified = "unverified-fixture";
  const missingReply = "missing-reply-fixture";
  const earlier = {...brief,trace:"search-older",updated:0,title:"Compare another search receipt"};
  const handoff = {kind:"conversation sample",trace:"sample",tool_argument_handoffs:[{
    invocation:"lookup-1",tool:"lookup",status:"changed",changed_fields:["/destination"],
    proposal:{span_id:"proposal",field:"gen_ai.output.messages",message_index:0,part_index:0},
    execution:{span_id:"execute",field:"gen_ai.tool.call.arguments"},
  }],tool_handoff:{
    tool:"lookup",delivery:"equivalent_json",result_in_model_input:'{"count": 4}',recorded_reply:"I’ll look it up.",
    execution:{span_id:"execute",field:"gen_ai.tool.call.result"},
    received:{span_id:"reply",field:"gen_ai.input.messages",message_index:3},
    reply:{span_id:"reply",field:"gen_ai.output.messages",message_index:0}
  }};
  const retrieval = {kind:"conversation sample",trace:"retrieval",retrieval_input:{
    answer_call:"answer",passages:[{
      id:"handover-note",retrieval_call:"retrieval-span",excerpt:"The shipment was collected on Monday.",
      origin:{span_id:"retrieval-span",field:"retrieval.documents.0.document.content"},
      location:{status:"unique",pointer:"/messages/1/content",bytes:[8,45]}
    }],
    delivery_changes:[{document_identity:"shipment",retrieval_call:"retrieval-span",retrieved_text:"The shipment was collected on Monday.",
      received_text:"The shipment was collected on Tuesday.",
      retrieval_evidence:{span_id:"retrieval-span",field:"retrieval.documents.0.document.content"},
      request_location:{status:"unique",pointer:"/messages/1/content",bytes:[8,46]}}]
  }};
  const diagnosis = {workflow:"handoff-fixture",trace:"sample",status:"investigate",updated:2,title:"Check why the lookup stopped",
    body:"Replay the final request and check whether another tool call follows.",questions:[],
    observations:["The model received the count and promised to look it up."],
    evidence:[{kind:"captured diagnosis",trace:"sample",excerpts:[{role:"received_tool_result",excerpt:'{"count": 4}',
      location:{span_id:"reply",field:"gen_ai.input.messages",message_index:3,part_index:0}},
    {role:"tool_definition",excerpt:'{"additionalProperties":false}',
      location:{span_id:"proposal",field:"a2context.request.body"},request_location:{pointer:"/tools/0/function/parameters"}},
    {role:"retrieval_query",label:"Search query in provider request",excerpt:"Which shipments arrived?",
      location:{span_id:"reply",field:"a2context.request.body"},
      request_location:{pointer:"/messages/1/content",bytes:[12,36]}},
    {role:"user",label:"User message in provider request",requirement:true,truncated:true,omitted_prefix:true,
      excerpt:"Tell me how many shipments arrived.",
      location:{span_id:"reply",field:"a2context.request.body",message_index:2},
      request_location:{status:"unique",pointer:"/messages/2/content",bytes:[0,35]}},
    {role:"retrieved_passage",label:"Retrieved passage in provider request",excerpt:"The shipment was collected on Monday.",
      location:{span_id:"reply-later",field:"a2context.request.body"},
      request_location:{pointer:"/messages/1/content",bytes:[48,85]},
      runtime_retention:"unknown_after_truncation",
      source_origin:{span_id:"retrieve",field:"retrieval.documents.0.document.content"}},
    {role:"document_before_delivery",label:"Changed range in retrieved document",excerpt:"A signature is required.",
      location:{span_id:"retrieve",field:"retrieval.documents.0.document.content"},document_bytes:[85,109]},
    {role:"document_at_delivery",label:"Corresponding range in provider request",excerpt:"",
      location:{span_id:"reply-changed",field:"a2context.request.body"},
      request_location:{pointer:"/messages/1/content",bytes:[85,85]}},
    {role:"application_response",label:"Application response",excerpt:"The shipment is ready.",
      location:{span_id:"app-root",field:"a2context.application.response"}},
    {role:"application_task",label:"Original application task",excerpt:"Confirm whether the shipment was collected.",requirement:true,
      location:{span_id:"app-root",field:"a2context.application.task"}}]}]};
  const feed = page.getByRole("region",{name:"Recommendations",exact:true});
  const offline = route => route.fulfill({status:503,json:{message:"Analyst unavailable"}});
  await page.route("**/api/sidecar/chat-config*", offline);
  for (const path of ["/", "/?workflow=exchange-agent"]) {
    await page.goto(new URL(path,base).href);
    await feed.getByRole("heading",{name:"Check current approval before dispatch"}).waitFor();
    await feed.getByRole("button",{name:"Investigate"}).first().click();
    await page.getByRole("region",{name:"Answer canvas"}).getByRole("heading").first().waitFor();
    assert.equal(new URL(page.url()).pathname,"/");
    await page.getByRole("button",{name:"Back to recommendations"}).click();
    await feed.getByRole("heading",{name:"Check current approval before dispatch"}).waitFor();
  }
  await page.unroute("**/api/sidecar/chat-config*", offline);
  await page.route("**/api/sidecar/chat-config*", route => route.fulfill({json:{ambient:true,models:[]}}));
  const questions = [];
  await page.route("**/api/sidecar/ambient*", route => {
    const params = new URL(route.request().url()).searchParams;
    const workflow = params.get("workflow");
    if (workflow === sourceGap.workflow) {
      return route.fulfill({json:{briefs:[sourceGap],model:"fixture",state:"Watching",trace_work:{}}});
    }
    if (workflow === recurring && params.has("offset")) {
      const rows = [6,5,4,3,2,1].map(updated => ({trace:"repeat-"+updated,updated}));
      const offset = Number(params.get("offset"));
      return route.fulfill({json:{rows:rows.slice(offset,offset+5),next_offset:offset === 0 ? 5 : null}});
    }
    if (workflow === recurring) {
      return route.fulfill({json:{briefs:[params.get("trace") === "repeat-1" ? firstRepeat : repeated],
        model:"fixture",state:"Watching",trace_work:{}}});
    }
    if (route.request().method() === "POST") questions.push(route.request().postDataJSON());
    return route.fulfill({json:route.request().method() === "POST"
      ? {...brief,title:"Two empty searches",body:"Inspect the recorded search terms.",evidence:[handoff,retrieval]}
      : {briefs:[brief,diagnosis,quiet,{...quiet,workflow:unverified,assessment:"unverified_recommendation"},
        ...(workflow ? [earlier] : [])].filter(b => !workflow || b.workflow === workflow),model:"fixture",state:"Watching",
        trace_work:{pending:!workflow || workflow === pending ? 2 : 0,
          analysis_error:workflow === failed ? 1 : 0,insufficient_capture:workflow === missingReply ? 1 : 0,
          unverified_recommendation:workflow === unverified ? 1 : 0}}});
  });
  await page.goto(base);
  await feed.locator("article.card").first().waitFor();
  await feed.getByRole("heading",{name:brief.title}).waitFor();
  await page.getByRole("status").filter({hasText:"2 traces pending"}).waitFor();
  assert.equal(await feed.locator("article").first().locator("h2").textContent(),brief.title);
  assert.equal(await feed.locator("article.ambient-card").count(),2);
  assert.ok(await feed.locator("article.card:not(.ambient-card)").count() > 0);
  const recorded = feed.locator("article.card").filter({hasText:"Rule conflict"}).first();
  await recorded.getByText("Supporting evidence",{exact:true}).click();
  await recorded.getByText("Captured declarations",{exact:true}).waitFor();
  assert.equal(page.url(),new URL("/",base).href);
  assert.equal(await page.getByRole("textbox",{name:"Ask the ambient analyst"}).isVisible(),false);
  await feed.getByRole("link",{name:"Open Search fixture"}).click();
  await feed.locator("article.ambient-card:focus").getByRole("heading",{name:brief.title}).waitFor();
  assert.equal(new URL(page.url()).pathname,"/");
  const suggestion = page.locator(".ambient-brief article").filter({hasText:earlier.title});
  await suggestion.getByRole("button",{name:question}).click();
  await page.locator(".ambient-answers").getByText("Inspect the recorded search terms.").waitFor();
  const answer = page.locator(".ambient-answers");
  assert.equal(questions.at(-1).trace, earlier.trace);
  await answer.getByText(question,{exact:true}).and(page.locator(":focus")).waitFor();
  await answer.getByText("Supporting evidence (2)",{exact:true}).click();
  await answer.getByText('{"count": 4}',{exact:true}).waitFor();
  await answer.getByText("The tool output and its received copy have the same decoded JSON values.",{exact:true}).waitFor();
  await answer.getByText("Model input · reply / gen_ai.input.messages / message 3",{exact:true}).waitFor();
  await answer.getByText("Changed fields · /destination",{exact:true}).waitFor();
  await answer.getByText("Execution · execute / gen_ai.tool.call.arguments",{exact:true}).waitFor();
  await answer.getByText("Retrieved passage excerpts",{exact:true}).click();
  await answer.getByText("The shipment was collected on Monday.",{exact:true}).waitFor();
  await answer.getByText("answer / /messages/1/content / UTF-8 bytes 8–45",{exact:true}).waitFor();
  await answer.getByText("In the provider request · The shipment was collected on Tuesday.",{exact:true}).waitFor();
  await answer.getByText("answer / /messages/1/content / UTF-8 bytes 8–46",{exact:true}).waitFor();
  await suggestion.locator("summary").click();
  await suggestion.getByText("2 empty · 0 with documents · 0 unknown").waitFor();
  await Promise.all([
    page.waitForResponse(response => response.url().includes("/api/sidecar/ambient") && response.request().method() === "POST"),
    page.locator(".ambient-brief article").filter({hasText:brief.title}).getByRole("button",{name:question}).click(),
  ]);
  assert.equal(questions.at(-1).trace, brief.trace);
  assert.deepEqual(questions.at(-1).history, []);
  await page.goto(new URL("/?workflow=handoff-fixture",base).href);
  const card = page.locator(".ambient-card");
  await card.getByText(diagnosis.observations[0],{exact:true}).waitFor();
  await card.getByText(diagnosis.body,{exact:true}).waitFor();
  await card.locator("summary").click();
  await card.getByText("reply / gen_ai.input.messages / message 3 / part 0",{exact:true}).waitFor();
  await card.getByText("Captured input · /tools/0/function/parameters",{exact:true}).waitFor();
  await card.getByText("Search query in provider request",{exact:true}).waitFor();
  await card.getByText("Requirement · User message in provider request",{exact:true}).waitFor();
  await card.getByText("…Tell me how many shipments arrived.",{exact:true}).waitFor();
  await card.getByText("Captured input · /messages/1/content / UTF-8 bytes 12–36",{exact:true}).waitFor();
  await card.getByText("Retrieved from · retrieve / retrieval.documents.0.document.content",{exact:true}).waitFor();
  await card.getByText("Sent in the request. The runtime shortened the prompt and did not report which text it retained.",{exact:true}).waitFor();
  await card.getByText("Application response",{exact:true}).waitFor();
  await card.getByText("The shipment is ready.",{exact:true}).waitFor();
  await card.getByRole("link",{name:"app-root / a2context.application.response",exact:true}).waitFor();
  await card.getByText("Requirement · Original application task",{exact:true}).waitFor();
  await card.getByRole("link",{name:"app-root / a2context.application.task",exact:true}).waitFor();
  await card.getByRole("link",{name:"reply-later / a2context.request.body",exact:true}).waitFor();
  await card.getByRole("link",{name:"retrieve / retrieval.documents.0.document.content / UTF-8 bytes 85–109",exact:true}).waitFor();
  await card.getByText("No text in this range",{exact:true}).waitFor();
  await card.getByText("Captured input · /messages/1/content / UTF-8 bytes 85–85",{exact:true}).waitFor();
  const coordinates = "reply / a2context.request.body";
  const evidenceHref = await card.getByRole("link",{name:coordinates,exact:true}).getAttribute("href");
  assert.equal(new URL(evidenceHref,base).pathname,"/");
  await page.goto(new URL(evidenceHref,base).href);
  await page.reload();
  await card.getByRole("link",{name:coordinates,exact:true}).and(page.locator(":focus")).waitFor();
  await card.getByText("Which shipments arrived?",{exact:true}).waitFor();
  await page.goto(new URL(evidenceHref.replace("review=2","review=1"),base).href);
  await page.reload();
  await page.getByRole("status").filter({hasText:"This link refers to evidence from an earlier review."}).waitFor();
  assert.equal(await card.locator("details[open]").count(),0);
  await page.goto(new URL(evidenceHref.replace("recommendation=sample","recommendation=unavailable"),base).href);
  await page.reload();
  await page.getByRole("status").filter({hasText:"This review is no longer in the recommendations feed."}).waitFor();
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  await page.goto(new URL("/?workflow=quiet-fixture",base).href);
  await page.getByText("No recommendations in the latest sample.",{exact:true}).waitFor();
  assert.equal(await feed.locator("article").count(),0);
  await page.goto(new URL(`/?workflow=${pending}`,base).href);
  await feed.getByText("Reviewing captured activity…",{exact:true}).waitFor();
  assert.equal(await feed.locator("article").count(),0);
  await page.goto(new URL(`/?workflow=${failed}`,base).href);
  await feed.getByText("The analyst couldn’t finish reviewing this activity.",{exact:true}).waitFor();
  await page.getByRole("status").filter({hasText:"1 review failed"}).waitFor();
  await page.goto(new URL(`/?workflow=${unverified}`,base).href);
  await feed.getByText("The analyst couldn’t verify a recommendation from this evidence.",{exact:true}).waitFor();
  await page.getByRole("status").filter({hasText:"1 suggestion withheld"}).waitFor();
  assert.equal(await feed.locator("article").count(),0);
  const health = await (await page.request.get(new URL("/api/sidecar/health",base).href)).json();
  await page.route(`**/api/sidecar/summary?workflow=${missingReply}`, route => route.fulfill({json:{captured_conversations:1}}));
  await page.route(`**/api/sidecar/health?workflow=${missingReply}`, route => route.fulfill({json:{...health,
    coverage:{...health.coverage,traces:1,inference_spans:1,with_request:1,with_request_and_output:0}}}));
  await page.goto(new URL(`/?workflow=${missingReply}`,base).href);
  await feed.getByRole("heading",{name:"The replies are missing"}).waitFor();
  await page.getByRole("status").filter({hasText:"1 request with insufficient evidence"}).waitFor();
  assert.equal(await feed.getByRole("heading",{name:"The replies are missing"}).isVisible(),true);
  await page.goto(new URL("/?workflow="+recurring,base).href);
  const grouped = feed.locator("article.ambient-card");
  await grouped.getByText("6 affected traces",{exact:true}).click();
  const occurrences = grouped.locator(".ambient-occurrences");
  await occurrences.locator("li").nth(4).waitFor();
  await occurrences.getByRole("button",{name:"Show more occurrences"}).click();
  const older = occurrences.locator('a[href$="#recommendation=repeat-1"]');
  await older.click();
  await feed.locator("article.ambient-card:focus").getByRole("heading",{name:firstRepeat.title}).waitFor();
  assert.equal(new URL(page.url()).searchParams.get("workflow"),recurring);
  assert.equal(await grouped.count(),1);
  await page.goto(new URL("/?workflow="+sourceGap.workflow,base).href);
  const source = feed.locator("article.ambient-card");
  const before = page.url();
  const calls = questions.length;
  await source.getByRole("button",{name:"Review the suggested source"}).click();
  await source.getByText('depot · "Dublin"',{exact:true}).waitFor();
  await source.getByText("Provider request checked · second / a2context.request.body",{exact:true}).waitFor();
  assert.equal(page.url(),before);
  assert.equal(questions.length,calls);
  const receipt = source.getByRole("link",{name:"app / a2context.application.response"});
  await page.goto(new URL(await receipt.getAttribute("href"),base).href);
  await page.reload();
  await receipt.and(page.locator(":focus")).waitFor();
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
} finally {
  await browser.close();
}
