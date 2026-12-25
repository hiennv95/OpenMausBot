use super::super::spec::{BASE, Spec, select_model, words};

pub(in super::super) const SPEC: Spec = Spec {
    kind: "ompAgent",
    name: "OMP",
    cli: "omp",
    keep: &[
        "CLINE_API_KEY",
        "ANTHROPIC_API_KEY",
        "FACTORY_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "KIMI_API_KEY",
        "MOONSHOT_API_KEY",
        "MINIMAX_API_KEY",
        "OPENAI_API_KEY",
        "GROQ_API_KEY",
        "GREENFERENCE_API_KEY",
        "MODELGO_API_KEY",
        "META_API_KEY",
        "DEEPSEEK_API_KEY",
        "CURSOR_API_KEY",
        "CURSOR_AUTH_TOKEN",
        "QODER_PERSONAL_ACCESS_TOKEN",
    ],
    asks: false,
    args: |_| words(&["acp"]),
    auth: |offered, _, _| offered.contains(&"agent").then(|| "agent".to_owned()),
    steps: |launch, session| select_model("OMP", launch, session, Some("agent-default")),
    images: true,
    ..BASE
};
