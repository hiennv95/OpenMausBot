# OpenMausBot standalone Rust migration goal

Build a lightweight, secure OSS distribution for people running OpenMausBot on their own computers or low-resource servers. Preserve the complete supported OSS experience, working behavior, public contracts, user data, security guarantees, and community ecosystem. The author's published mobile app must interoperate as shipped. The current milestone integrates the Rust backend and project-owned Companion with the existing Electron and React desktop. Independent agent execution follows backend parity. Desktop host replacement and related React changes are scheduled for the follow-up desktop milestone.

Published mobile support covers **I already use MausBot on my computer** and the paired workflows it opens. **Get MausBot Cloud** and **Sign in** on the mobile welcome screen are outside the standalone migration scope.

Operate independently of mandatory official hosted services while preserving supported capabilities. Treat a hosted dependency with no demonstrated replacement as an open product conflict. Document the affected behavior, alternatives, and evidence before asking for a decision. Preserve licensing and redistribution restrictions and exclude unauthorized Enterprise code from the distribution.

The complete backend must stay within **30,000,000 bytes** of peak simultaneous resident memory under the agreed workloads, including Companion and all mandatory backend helpers, with no measured client-facing performance regression. The final execution environment must support **34 genuinely concurrent, independent bot runtimes within 1,000,000,000 bytes**. Security, data integrity and supported functionality apply under both budgets.

The [implementation plan](plan.md) defines the evidence required for each milestone and for final acceptance. The [compatibility inventory](../verification/upstream-features.json) tracks upstream behavior, dispositions and evidence.
