import assert from "node:assert/strict";
import { once } from "node:events";
import { mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import path from "node:path";

export async function checkCodebuddyForms(evaluate, eventually, profile) {
  const cli = path.join(profile, "CodeBuddy 表单.cjs");
  await writeFile(cli, `
    const assert = require('node:assert/strict');
    const args = process.argv.slice(2);
    assert.equal(args[args.indexOf('--tools') + 1], 'AskUserQuestion');
    assert(args.includes('--strict-mcp-config'));
    const send = packet => console.log(JSON.stringify(packet));
    const request = (id, payload) => send({ type: 'control_request', request_id: id, request: payload });
    const questions = [{ question: '选择目标', options: [{ label: '测试环境' }, { label: '演示环境' }] },
      { question: '备注' }];
    require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
      const frame = JSON.parse(line);
      if (frame.request?.subtype === 'initialize') {
        assert.deepEqual(frame.request.capabilities, { askUserQuestion: true, elicitation: { form: true } });
        send({ type: 'control_response', response: { request_id: frame.request_id, subtype: 'success', response: {} } });
      } else if (frame.type === 'user') {
        request('schema', { subtype: 'elicitation_create', mode: 'form', message: '选择项目',
          requestedSchema: { type: 'object', properties: { project: { type: 'string', title: '项目' } }, required: ['project'] } });
      } else if (frame.response?.request_id === 'schema') {
        assert.deepEqual(frame.response.response, { action: 'accept', content: { project: '示例' } });
        send({ type: 'stream_event', event: { type: 'content_block_start', index: 0,
          content_block: { type: 'tool_use', name: 'AskUserQuestion', id: 'question' } } });
        request('question', { subtype: 'can_use_tool', tool_name: 'AskUserQuestion', tool_use_id: 'question', input: { questions } });
      } else if (frame.response?.request_id === 'question') {
        assert.deepEqual(frame.response.response, { allowed: true, tool_use_id: 'question',
          updatedInput: { questions, answers: { '选择目标': '演示环境', '备注': '只读检查' } } });
        request('denied', { subtype: 'can_use_tool', tool_name: 'Bash', tool_use_id: 'denied', input: {} });
      } else if (frame.response?.request_id === 'denied') {
        assert.equal(frame.response.response.allowed, false);
        request('declined', { subtype: 'elicitation_create', mode: 'form', message: '关闭表单',
          requestedSchema: { type: 'object', properties: {} } });
      } else if (frame.response?.request_id === 'declined') {
        assert.deepEqual(frame.response.response, { action: 'decline' });
        send({ type: 'result', subtype: 'success', result: '表单完成' });
      }
    });
  `);
  const request = "codebuddy-forms-fixture";
  const chat = "codebuddy-forms-chat";
  const args = [request, chat, "codebuddy", "Verify forms", profile, null, null, null, [], [],
    null, null, null, { HOME: profile, USERPROFILE: profile }, cli, null, "confirm", { persistSession: false }, false, true];
  assert.equal((await evaluate(`(() => {
    const api = window.netcatty, id = ${JSON.stringify(request)};
    const state = window.codebuddyForms = { events: [], done: false, error: null };
    const off = [api.onAiSdkAgentEvent(id, value => state.events.push(value)),
      api.onAiSdkAgentDone(id, () => { state.done = true; off.forEach(fn => fn()); }),
      api.onAiSdkAgentError(id, value => { state.error = value; off.forEach(fn => fn()); })];
    return api.aiSdkAgentStream(...${JSON.stringify(args)});
  })()`)).ok, true);
  const get = () => evaluate("window.codebuddyForms");
  const item = (events, index) => events.filter(({ type }) => type === "elicitation-create")[index];
  const form = async (index) => {
    const state = await eventually(get, (state) => state.error || item(state.events, index), `CodeBuddy form ${index + 1}`);
    assert.equal(state.error, null, state.error);
    return item(state.events, index);
  };
  const respond = (id, action, content) => evaluate(`netcatty.aiSdkAgentElicitationResponse(...${JSON.stringify([id, action, content])})`);
  try {
    const schema = await form(0);
    assert.equal(schema.request.message, "选择项目");
    assert.equal((await respond(schema.elicitationId, "accept", { project: "示例" })).ok, true);
    const question = await form(1);
    assert.equal(question.request.source, "codebuddy-native");
    assert.equal(question.request.requestedSchema.properties.q0.oneOf[1].title, "演示环境");
    assert.equal((await respond(question.elicitationId, "accept", { q0: "9" })).ok, false);
    assert.equal((await respond(question.elicitationId, "accept", { q0: "1", q1: "只读检查" })).ok, true);
    assert.equal((await respond(question.elicitationId, "accept", { q0: "0", q1: "过期" })).ok, false);
    const declined = await form(2);
    assert.equal((await respond(declined.elicitationId, "decline", null)).ok, true);
    const finished = await eventually(get, (state) => state.done || state.error, "CodeBuddy response after forms");
    assert.equal(finished.error, null, finished.error);
    assert.equal(finished.events.filter(({ type }) => type === "elicitation-complete").length, 3);
    assert.equal(finished.events.filter(({ type }) => type === "text-delta").map(({ textDelta }) => textDelta).join(""), "表单完成");
    console.log("Windows WebView2 carried CodeBuddy form accept, validation, denial, decline and cleanup through the original conversation events.");
  } finally {
    await evaluate(`netcatty.aiSdkAgentCleanup(${JSON.stringify(chat)})`).catch(() => {});
  }
  if (process.env.NETCATTY_TEST_CODEBUDDY_CLI) {
    await checkCliQuestion(evaluate, eventually, profile, process.env.NETCATTY_TEST_CODEBUDDY_CLI);
  }
}

async function checkCliQuestion(evaluate, eventually, profile, cli) {
  const home = path.join(profile, "CodeBuddy 问答配置");
  await mkdir(home);
  const failures = [];
  let round = 0;
  const question = { question: "目标环境", header: "示例", multiSelect: false,
    options: [{ label: "开发环境", description: "本地开发" }, { label: "测试环境", description: "回环测试" }] };
  const server = createServer(async (request, response) => {
    try {
      assert.equal(request.url, "/chat/completions");
      const payload = JSON.parse(Buffer.concat(await Array.fromAsync(request)));
      assert.deepEqual(payload.tools?.map(({ function: item }) => item.name), ["AskUserQuestion"]);
      round++;
      if (round > 1) {
        const reply = payload.messages.findLast(({ role }) => role === "tool");
        assert.match(JSON.stringify(reply), /测试环境/);
      }
      response.writeHead(200, { "Content-Type": "text/event-stream" });
      const send = (delta, finish_reason = null) => response.write(`data: ${JSON.stringify({
        id: `codebuddy_question_${round}`, object: "chat.completion.chunk", created: 1, model: payload.model,
        choices: [{ index: 0, delta, finish_reason }],
      })}\n\n`);
      send({ role: "assistant", content: "" });
      if (round === 1) {
        send({ tool_calls: [{ index: 0, id: "fixture-question", type: "function", function: {
          name: "AskUserQuestion", arguments: JSON.stringify({ questions: [question] }),
        } }] });
        send({}, "tool_calls");
      } else {
        send({ content: "已选测试环境" });
        send({}, "stop");
      }
      response.end("data: [DONE]\n\n");
    } catch (error) {
      failures.push(error);
      if (!response.headersSent) response.writeHead(400, { "Content-Type": "application/json" });
      response.end('{"error":{"message":"Invalid CodeBuddy fixture request"}}');
    }
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const chat = "codebuddy-native-cli-chat";
  const id = "codebuddy-native-cli-request";
  try {
    const env = { HOME: home, USERPROFILE: home, CODEBUDDY_API_KEY: "fixture-question-key",
      CODEBUDDY_AUTH_TOKEN: "fixture-question-token", CODEBUDDY_BASE_URL: `http://127.0.0.1:${server.address().port}` };
    const args = [id, chat, "codebuddy", "请询问目标环境", home, null, "netcatty-fixture", null, [], [],
      null, null, null, env, cli, null, "confirm", { persistSession: false }, false, true];
    assert.equal((await evaluate(`(() => {
      const api = window.netcatty, id = ${JSON.stringify(id)};
      const state = window.codebuddyCliQuestion = { events: [], done: false, error: null };
      const off = [api.onAiSdkAgentEvent(id, value => state.events.push(value)),
        api.onAiSdkAgentDone(id, () => { state.done = true; off.forEach(fn => fn()); }),
        api.onAiSdkAgentError(id, value => { state.error = value; off.forEach(fn => fn()); })];
      return api.aiSdkAgentStream(...${JSON.stringify(args)});
    })()`)).ok, true);
    const get = () => evaluate("window.codebuddyCliQuestion");
    const wait = await eventually(get, (state) => state.error || state.done || failures.length ||
      state.events.some(({ type }) => type === "elicitation-create"), "native CodeBuddy question", 33000);
    assert.deepEqual(failures, []);
    assert.equal(wait.error, null, wait.error);
    const form = wait.events.find(({ type }) => type === "elicitation-create");
    assert.equal(form?.request.source, "codebuddy-native", JSON.stringify(wait));
    assert.equal((await evaluate(`netcatty.aiSdkAgentElicitationResponse(${JSON.stringify(form.elicitationId)}, "accept", { q0: "1" })`)).ok, true);
    const finished = await eventually(get, (state) => state.done || state.error || failures.length, "native CodeBuddy answer", 33000);
    assert.deepEqual(failures, []);
    assert.equal(finished.error, null, finished.error);
    assert.equal(round, 2);
    assert.equal(finished.events.filter(({ type }) => type === "text-delta").map(({ textDelta }) => textDelta).join(""), "已选测试环境");
    console.log("The pinned CodeBuddy CLI returned the chosen form answer to its loopback model with only AskUserQuestion available.");
  } finally {
    await evaluate(`netcatty.aiSdkAgentCleanup(${JSON.stringify(chat)})`).catch(() => {});
    server.closeAllConnections();
    server.close();
  }
}
