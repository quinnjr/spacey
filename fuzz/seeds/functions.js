function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
var add = function (a, b) { return a + b; };
var bound = add.bind(null, 1);
(function () { 'use strict'; return [fib(10), bound(2), add.apply(null, [3, 4]), arguments.length]; })(1, 2);
