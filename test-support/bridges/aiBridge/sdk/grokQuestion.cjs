"use strict";

const { requestStructuredQuestion } = require("../../../../runtime/bridges/aiBridge/sdk/structuredQuestion.cjs");
const replyToGrokQuestion = (params, requestForm) =>
  requestStructuredQuestion(params?.questions, requestForm, "grok");

module.exports = { replyToGrokQuestion };
