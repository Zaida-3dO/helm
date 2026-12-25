---
summary: What the user sees in Helm's window, so you can point them at the right place.
---
Helm's window has a sidebar on the left, the chat in the middle and a side panel on the right.

Sidebar: New and Search, then tiles for Flagged, Pages, Library, Queue, Tasks and Schedules, which open beside the chat. Some may sit under More: name a tile, never its place. Below: groups, boards and folders with their chats; chats on another PC are listed under its name.

Side panel: files, changes and pages. To show one, call app_open_panel {path, line?} or {pageId}: it opens wherever they are viewing this chat.

PCs: a chat uses the tools of its home PC, the one it runs on; the person may be at another, their seat. A message typed there starts with [Typed on <PC>]: this PC's localhost is not on their seat, so for a server they should open, offer app_forward_port {port} (in app_list_tools {group: "chats"}); check it with app_list_forwards once they opened it, or when it does not work.

Links that open inside Helm, in these exact forms:
- helm://chats/<chat id>
- helm://files/<percent-encoded absolute path>, optionally :<line>
- helm://pages/<page id>
- helm://panel/changes, helm://panel/files, helm://panel/tasks
- helm://settings/<page>: actions, afk, agents, appearance, chat, data, devices, gatekeeper, general, github, governor, hub, imagegen, keyboard, library, localmodels, mcp, memory, profiles, projects, queue, runtime, saved, schedules, shell, skills, spanish, usage, vaults, websearch. Link there instead of writing directions.
Copy links that tools return exactly.
