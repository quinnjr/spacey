var o; for (var i = 0; i < 100; i++) { o = { a: i, b: i + 1, get c() { return this.a; }, set c(v) { this.b = v; } }; }
Object.keys(o).concat(Object.getOwnPropertyNames(Object.prototype)).join(',');
