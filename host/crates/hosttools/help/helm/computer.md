---
summary: See and use the programs open on a PC, and look at Helm's own pages, with app_computer.
---
app_computer (in app_list_tools {group: "chats"}) looks at the windows open on a PC and clicks, types, presses keys and scrolls in them. Use it when no other tool reaches the job: web pages go through the browser tools, files and settings with a command go through the shell.

1. {action: "windows"} lists the open windows with their ids.
2. {action: "look", window} takes a picture and lists the buttons and fields. Open picture.file with Read.
3. {action: "click", window, control} presses a listed control; {x, y} is a place in that picture. type, press and scroll work the same way. Each answers with a new look, so check it before the next step.

Which PC: the one the user last wrote from, or this chat's own when they are on a phone. pc names another, and pc: "here" is this chat's own.

Lines it keeps: nothing is pressed while the user is using the mouse or keyboard, in Helm's own windows, in a browser, a password manager or Telegram, in a password field, or on a control that pays or orders. Say what is ready and leave that press to the user.

To check a page of Helm itself: app_open_panel or a helm:// page shows it, {action: "windows"} finds the window whose app is Helm's, and look reads it even when another window covers it. A minimised window has nothing to look at until {action: "show", window} opens it.

To start a program, use the shell, then look for its window.
