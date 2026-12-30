---
before: stop
commands: git * add * -A, git * add * --all, git * add * ., git * add * :/, git * add * -u, git * commit * -a, git * commit * -am
---
# Stage only your own files

Others may have changes in this tree. Read `git status`, then stage what is yours with `git add <paths>`. If everything there is yours, make the call again.
