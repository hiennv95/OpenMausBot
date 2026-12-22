#!/bin/bash
# $1 = profile file
R=$(mktemp -d /tmp/omb-sb.XXXX); R=$(cd "$R" && pwd -P)
mkdir -p $R/a/ws $R/a/home $R/a/tmp $R/b/ws; echo SECRET=1 > $R/b/ws/.env; ln -s $R/b/ws/.env $R/a/ws/link
run(){ /usr/bin/sandbox-exec -f $1 -D ENGINE=/bin/bash -D RUNTIME=/bin -D WORKSPACE=$R/a/ws -D HOME=$R/a/home -D TEMP=$R/a/tmp /bin/bash -c "$2" 2>&1 | head -1; echo "   -> ${PIPESTATUS[0]}"; }
echo "own rw:"; run $1 "echo hi > $R/a/ws/f && read l < $R/a/ws/f && echo \$l"
echo "other .env:"; run $1 "read l < $R/b/ws/.env && echo READ"
echo "symlink:"; run $1 "read l < $R/a/ws/link && echo READ"
echo "subshell:"; run $1 "/bin/bash -c 'read l < $R/b/ws/.env && echo READ'"
rm -rf $R
