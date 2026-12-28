function time(name, n, f) { var best = 1e9; for (var k = 0; k < 5; k++) { var t = Date.now(); f(n); best = Math.min(best, Date.now() - t); } console.log(name + '\t' + (best * 1e6 / n).toFixed(1)); }
var N = 1000000;
time('empty loop', N, function (n) { for (var i = 0; i < n; i++) {} });
time('add 4 locals', N, function (n) { var a = 1, b = 2, c = 3, d = 4, s; for (var i = 0; i < n; i++) { s = a + b + c + d; } });
time('call f()', N, function (n) { function f() {} for (var i = 0; i < n; i++) { f(); } });
time('call f(a,b,c)', N, function (n) { function f(a, b, c) {} for (var i = 0; i < n; i++) { f(1, 2, 3); } });
time('call f() 8 locals', N, function (n) { function f() { var a, b, c, d, e, g, h, j; } for (var i = 0; i < n; i++) { f(); } });
time('call captured arg', N, function (n) { function f(a) { return function () { return a; }; } for (var i = 0; i < n; i++) { f(1); } });
time('call uses arguments', N / 4, function (n) { function f() { return arguments; } for (var i = 0; i < n; i++) { f(1); } });
time('native Math.abs', N, function (n) { var f = Math.abs; for (var i = 0; i < n; i++) { f(1); } });
time('forEach callback', N, function (n) { var a = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10], f = function () {}; for (var i = 0; i < n / 10; i++) { a.forEach(f); } });
time('new F()', N / 4, function (n) { function F() {} for (var i = 0; i < n; i++) { new F(); } });
time('a[i] read', N, function (n) { var a = [1, 2, 3, 4], s; for (var i = 0; i < n; i++) { s = a[i & 3]; } });
(function () { function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } var best = 1e9; for (var k = 0; k < 4; k++) { var t = Date.now(); fib(25); best = Math.min(best, Date.now() - t); } console.log('fib, per call\t' + (best * 1e6 / 242785).toFixed(1)); })();
