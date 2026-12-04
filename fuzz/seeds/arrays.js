var a = [3, 1, 2];
a.sort(function (x, y) { return x - y; });
a.push.apply(a, [4, 5]);
[a.map(function (x) { return x * 2; }), a.filter(function (x) { return x & 1; }),
 a.reduce(function (p, c) { return p + c; }, 0), a.indexOf(4), a.slice(-2), a.splice(1, 1), new Array(3).length];
