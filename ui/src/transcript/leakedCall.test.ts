import assert from 'node:assert/strict';
import { test } from 'node:test';
import { splitLeakedCall } from './leakedCall.ts';

test('a tool call written out as text is split from what was said', () => {
  const call = '<tool_call>\n<function=mcp__app__chat>\n<parameter=action>archive</parameter>\n</function>\n</tool_call>';
  // [reply, said, the call is taken out]
  const rows: [string, string, boolean][] = [
    [`I'll leave that to your button.${call}`, "I'll leave that to your button.", true],
    [`Two at once:\n${call}\n${call}`, 'Two at once:', true],
    [call, '', true],
    [`Write it like this:\n\`\`\`\n${call}\n\`\`\``, '', false],
    ['The <tool_call> tag is how the format starts.', '', false],
    ['It ends with </function>', '', false],
  ];
  for (const [reply, said, taken] of rows) {
    const got = splitLeakedCall(reply);
    assert.equal(got.said, taken ? said : reply, reply);
    assert.equal(got.call !== '', taken, reply);
  }
});
