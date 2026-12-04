var out = [];
outer: for (var i = 0; i < 5; i++) {
  for (var k in { x: 1, y: 2 }) { if (k === 'y') continue outer; out.push(k + i); }
  switch (i % 3) { case 0: out.push('zero'); break; case 1: default: out.push('other'); }
}
try { null.x; } catch (e) { out.push(e instanceof TypeError); } finally { out.push('done'); }
do { i--; } while (i > 0);
typeof out + void 0 + (i ? 'a' : 'b');
