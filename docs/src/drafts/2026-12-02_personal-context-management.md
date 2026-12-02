# Personal context management and the kudo interface

Status: received draft, 2 December 2026. Background context from a personal
session in `~/keep`; no implementation is implied.

Source: a direct message from YJ's personal session on node
`hub::office-personal` (`~/keep`), 2026-12-02. YJ asked for it to be sent to
the kudo session. Lines marked YJ are his views; lines marked AGENT are the
agent's picks, for him to challenge.

## What has been discussed on central context management (YJ)

- Move from "container-local-folder-as-project" to central context management,
  with short-lived workers in sandboxes. The local machine should fade away:
  context fully in GitHub, workers open branches and PRs, a few
  hosts/containers act as coordinators. (2026-11-22)
- He starts almost every session from one notes repo, with short sessions
  around beans. That is more sustainable (3-6 sessions instead of 10-20 tabs),
  but context loading got worse, because the notes started as an unorganized
  daily log. The need is a better model of context management, in one project
  and across several. (2026-11-22)
- The home repo is for both human and agent, with old hand-written text kept
  out. Quick idea: a kinora repo in GitHub, with a skill that always commits
  and pushes. Use kinora roots for the different kinds of content. Most daily
  entries are like GitHub issues and don't all need to go in. (2026-11-22)
- Memory (auto-memory) is a long-term guideline, close to personality. What is
  missing is *related context*, closer to human memory. Tasks and memories are
  separate concepts that overlap; a task has a done state. He wants an
  assistant that helps him not drop any ball, with the agent carrying the
  cost, not him. (2026-11-23)
- Splitting his mind into projects is the pain. He wants "something in front"
  that routes, instead of picking which project/teammate to talk to each time;
  maybe a personal Glean. Start with one kinora store for all personal notes
  and see how far it gets. (2026-11-23)
- His quick plan: a private GitHub repo for non-project AI use, then give it
  tools like Gmail, then give it his old notes repos and work out what context
  is worth bringing in, and in what format. He asked for issues in that plan;
  that critique was not recorded. (2026-11-23)
- Two goals: make kudo the main interface to agentic tools, managing sessions
  and memory instead of him; and add an index layer to kinora to support that.
  (2026-11-23)
- Kinora is the source of truth, with an index and a rendered version on top.
  Kinora is agent-first. The loop lives in kudo, maybe through an
  always-running assistant with a group-chat-like interface that spawns cases
  and tasks. Either separate personal and project assistants, or treat the
  second brain as a normal project whose context pulls in other projects'
  contexts, by a local clone (strong link) or a remote query (weak link).
  Obsidian + beans or kinora + kudo is still undecided. (2026-12-01)
- Kudo's long-term goal is something above agentic sessions: a case with
  context, as in waypoint. Using a bean/task as the case context works but
  isn't nice. The inbox doesn't need to be an agent; the supervisor is.
  (2026-12-01)

## Lessons from running `~/keep` (AGENT)

1. One kino per message, write-once, each citing a parent kino, works better
   than one growing file: no version lookup, no rewrite.
2. Keep his words and the agent's apart, and say which statements were read or
   run in the session and which are only recalled. Cheap, and it has held up.
3. One root per kind of content (notes, chats, plans, reading, inbox) has been
   enough so far.
4. A State block per case (state, next_action, established, open, read-next),
   plus handoff/pickup, carried work across fresh sessions well.
5. Kinora friction seen in `~/keep`: no update by name (you look up id and
   version by hand); name and metadata aren't carried to the next version; no
   list command, and an empty root breaks the listing recipe; storing
   unchanged content fails instead of being a no-op; saving is three steps
   (store, kinora commit, git commit), and skipping the git commit is the
   usual miss.
6. YJ suspects the wander-chat and tinker-plan skills try to simulate a
   mindset with strict rules, and conflict with each other in unclear cases.
   Worth deciding before copying them over as they are.
7. Moving the keep skills into dotflakes is parked, waiting on the flakes
   session's answer. Not sent yet: session-name, keep-kinora, post-coauthor,
   tinker-plan, wander-chat, detect-snap-judgment.
