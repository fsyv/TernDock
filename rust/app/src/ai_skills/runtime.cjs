"use strict";

const { scanUserSkills, buildUserSkillsContext, toPublicUserSkillsStatus } =
  require('../../../../electron/bridges/ai/userSkills.cjs');

module.exports = async function request(profile, operation, payloadJson) {
  const app = { getPath: () => profile };
  if (operation === 'context') {
    const { prompt, selectedSkillSlugs } = JSON.parse(payloadJson);
    const { context, status } = await buildUserSkillsContext(app, prompt, selectedSkillSlugs);
    return JSON.stringify({ ok: true, context, status: toPublicUserSkillsStatus(status) });
  }
  return JSON.stringify({ ok: true, ...toPublicUserSkillsStatus(await scanUserSkills(app)) });
};
