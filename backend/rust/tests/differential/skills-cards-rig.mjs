import { upstreamPath } from "../../../../verification/upstream-source.mjs";

const json = (value) => JSON.stringify(value);

export const LIBRARY = { features: { skillsLibrary: true } };
const SKILLS = [["alpha", "Does alpha things"], ["beta", "Beta helper"], ["gamma", "Gamma, left off"]];


export const ARRANGE = `
  const { ensureSections } = await import(${json(upstreamPath("server/section-context.ts"))});
  ensureSections(["Sales", "Support"]);
  const { installLibrarySkill } = await import(${json(upstreamPath("server/skill-library.ts"))});
  for (const [name, description] of ${json(SKILLS)}) {
    const instructions = "---\\nname: " + name + "\\ndescription: " + description + "\\n---\\n# " + name + "\\nBody of " + name + "\\n";
    const done = installLibrarySkill({ name, instructions, source: "local-import", reviewState: "approved" });
    if ("error" in done) throw new Error(done.error);
  }
  store.createTask(bots.one, "Side chat", false);
  store.patchBot(bots.one, { assignedSkills: ["alpha"] });
`;

export const CARDS = `
  const { stageSkillWrite, applySkillWriteWithReceipt } = await import(${json(upstreamPath("server/skills.ts"))});
  const { skillCardCopy, skillRequestData, previousSkillVersion } = await import(${json(upstreamPath("server/skill-request-card.ts"))});
  const { learnSource } = await import(${json(upstreamPath("server/skill-learn.ts"))});
  const { stageSkillBatch } = await import(${json(upstreamPath("server/skill-batch.ts"))});
  const md = (name) => "---\\nname: " + name + "\\ndescription: " + name + " helper\\n---\\n# " + name + "\\nUse " + name + ".\\n";
  const from = (botId) => { const bot = store.bot(botId); return { botId, name: bot.name, color: bot.color }; };
  function receipt(botId, threadId, name, action = "create", target) {
    const staged = stageSkillWrite(botId, { action, targetName: target, files: [{ path: "SKILL.md", content: md(name) }], gist: name + " gist", source: learnSource("conversation") });
    if ("error" in staged) throw new Error(staged.error);
    const previous = previousSkillVersion(botId, staged);
    const done = applySkillWriteWithReceipt(botId, staged, () => {
      const copy = skillCardCopy(staged);
      const payload = skillRequestData({ botId, threadId, staged, applied: true, previous });
      store.appendMessage(threadId, { role: "bot", kind: "options", from: from(botId), card: {
        title: "Skill \\"" + staged.name + "\\" " + (action === "create" ? "enabled" : "updated"), subtitle: copy.subtitle, options: [], answered: "allow", autoApplied: true,
        requestId: payload.requestId, tool: copy.tool, skillRequest: payload } });
    });
    if ("error" in done) throw new Error(done.error);
  }
  const { createSkillsLibraryHost } = await import(${json(upstreamPath("server/host/skills-library.ts"))});
  function appendSkillRequestCard(args) {
    const copy = skillCardCopy(args.staged);
    const payload = skillRequestData(args), requestId = payload.requestId;
    const renamed = args.staged.action === "rename";
    store.appendMessage(args.threadId, { role: "bot", kind: "options", from: from(args.botId), card: {
      title: renamed ? "Skill \\"" + args.staged.from + "\\" renamed to \\"" + args.staged.name + "\\"" : "Skill \\"" + args.staged.name + "\\" updated", subtitle: copy.subtitle, options: [],
      answered: "allow", autoApplied: true, requestId, tool: copy.tool, skillRequest: payload } });
    return { requestId, summary: "renamed" };
  }
  const host = createSkillsLibraryHost({ store, cfg: { features: { skillsLibrary: true, shareLearnedSkills: "ask" } }, appendSkillRequestCard });
  async function batch(botId, threadId, names) {
    const done = await stageSkillBatch({ botId, threadId, value: { skills: names.map((name) => ({ action: "create", skill_md: md(name), source: "conversation", gist: name + " gist" })) }, direct: null,
      prepare: async (item) => item, editable: () => false, applyDirect: () => ({}),
      appendCard: (card) => {
        store.appendMessage(threadId, { role: "bot", kind: "options", from: from(botId), card: { title: "Apply " + names.length + " skills?", subtitle: "Review them", options: ["Apply", "Deny"], requestId: card.batchId, tool: "stage_skill", skillBatch: card } });
        return { requestId: card.batchId, summary: "Apply" };
      } });
    if (done.status !== 201) throw new Error(JSON.stringify(done));
  }
`;

/** The card messages of a thread, as one server shows them. */
export const cardsOf = async (ask, side, bot) => {
  const found = (await ask(side, "GET", "/api/bots?messages=0")).body.bots.find((one) => one.id === bot);
  const page = await ask(side, "GET", `/api/threads/${found.threadId}/messages?limit=100`);
  return { thread: found.threadId, cards: page.body.messages.filter((message) => message.card?.skillBatch || message.card?.skillRequest) };
};
