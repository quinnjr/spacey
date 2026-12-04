var s = 'The quick brown fox';
var m = /(\w+)\s+(?:quick)\b/i.exec(s);
[s.split(' ').reverse().join('-'), s.replace(/o/g, '0'), m && m[1], s.charCodeAt(4), s.substring(4, 9).toUpperCase(),
 encodeURIComponent('a b&c'), parseInt('ff', 16), (1234.5678).toFixed(2), String(-0), JSON.stringify({ a: [1, '2', null] })];
