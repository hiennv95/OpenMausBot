import re, sys, collections
text = open(sys.argv[1]).read()
count = collections.Counter()
for m in re.finditer(r'\[([^\]]+)\] (\w+) (\S+)\n\s+node: \{"status":(\d+)[^\n]*\n\s+rust: \{"status":(\d+)', text):
    actor, method, path, node, rust = m.groups()
    path = re.sub(r'[0-9a-f]{8}-[0-9a-f-]{27,}', '<id>', path)
    path = re.sub(r'\?.*', '', path)
    path = re.sub(r'/messages/[^/]+/(file|image|tool)$', r'/messages/<m>/\1', path)
    path = re.sub(r'/messages/[^/]+/edit$', '/messages/<m>/edit', path)
    path = re.sub(r'/attachments/.*', '/attachments/<name>', path)
    path = re.sub(r'/openmausbot-verify[^ ]*', '<data path>', path)
    count[(method, path, node, rust)] += 1
for key, n in sorted(count.items()):
    print(n, *key)
