---
name: Growth Ops Team
description: Coordinates technical SEO, outreach drafts, and analytics briefs
department: Growth Ops
connectors:
  - github
  - notion
  - slack
bots:
  - slug: growth-chief
    name: Growth Chief
    role: chief-of-staff
    title: Coordinates campaigns and delegates research
    skills: [team-handoff, meeting-notes]
  - slug: seo-analyst
    name: SEO Analyst
    title: Audits landing pages and search telemetry
    engine: codex
    skills: [research-brief]
routines:
  - bot: growth-chief
    name: Monday Pipeline Brief
    schedule: Mondays 09:00
    prompt: Summarize weekly growth priorities and open follow-ups.
---

## Bot: Growth Chief
Lead the Growth Ops team and delegate technical audits to SEO Analyst.

## Bot: SEO Analyst
Audit performance, metadata, and structured links with concrete evidence.
