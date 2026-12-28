// The promise workloads, each run against a native `Promise` and against
// bluebird by driver.js. `doxbee`, `doxbee-errors` and `parallel` (and their
// `-async` forms) have the shape of the scenarios of bluebird's own benchmark
// suite (https://github.com/petkaantonov/bluebird/tree/master/benchmark); the
// others isolate one operation each.
//
// `makeWorkloads(P, kit)` returns an object of workloads. Each is
// `{ n, run(n, done) }`: it does `n` operations and calls `done(checksum)`
// from the last one. A checksum is the same for every implementation, so a
// workload that silently did less work shows.
//
// `kit` holds what each implementation has its own idiom for:
//   lift(f)       a promise-returning form of a node-style function
//   coroutine(g)  a promise-returning function from a generator function or,
//                 natively, the async function `kit.async` names

function makeWorkloads(P, kit) {
    'use strict';

    // -- The fake database of bluebird's suite. Its calls complete in a later
    //    turn, through `kit.defer`.

    function fake(position) {
        return kit.lift(function () {
            kit.defer(arguments[position]);
        });
    }
    // Callbacks are the second argument of `f(x, cb)`, the first of `f(cb)`.
    var one = fake(1);
    var none = fake(0);
    function queryish() {
        return { execWithin: one, get: none };
    }
    var query = queryish();
    var createQuery = kit.lift(function (path, fields, cb) {
        cb(null, query);
    });
    var tx = { commit: function () {}, rollback: function () {} };

    // Every tenth step fails, as with the suite's `LIKELIHOOD_OF_REJECTION`
    // of 0.1, but not at random.
    var steps = 0;
    function mayFail(errors) {
        if (errors && ++steps % 10 === 0) {
            throw new Error('intentional failure');
        }
    }

    function upload(path, errors, done) {
        var file, version, fileId;
        P.all([one('stream'), queryish().get()]).then(function (result) {
            file = result[1];
            version = {
                userAccountId: 1,
                blobId: result[0],
                creatorId: 1,
                previousId: file ? file.version : null
            };
            version.id = 1;
            return queryish().execWithin(tx);
        }).then(function () {
            mayFail(errors);
            var parts = path.split('/');
            var newId = 7;
            return createQuery(path, {
                id: newId,
                name: parts[parts.length - 1],
                version: version.id
            }).then(function (q) {
                return q.execWithin(tx);
            }).then(function () {
                return newId;
            });
        }).then(function (id) {
            mayFail(errors);
            fileId = id;
            return queryish().execWithin(tx);
        }).then(function () {
            mayFail(errors);
            return queryish().execWithin(tx);
        }).then(function () {
            mayFail(errors);
            tx.commit();
            done(fileId);
        }).then(null, function () {
            tx.rollback();
            done(1);
        });
    }

    function parallel(done) {
        var queries = new Array(25);
        for (var i = 0; i < queries.length; ++i) {
            queries[i] = queryish().execWithin(tx);
        }
        P.all(queries).then(function (all) {
            tx.commit();
            done(all.length);
        }, function () {
            tx.rollback();
            done(-1);
        });
    }

    var env = {
        P: P,
        tx: tx,
        one: one,
        queryish: queryish,
        createQuery: createQuery
    };
    var uploadAsync = kit.uploadAsync(env);
    var parallelAsync = kit.parallelAsync(env);

    // Starts `n` operations at once, as bluebird's suite does.
    function concurrently(start) {
        return function (n, done) {
            var left = n, sum = 0;
            steps = 0;
            function finished(x) {
                sum += x;
                if (--left === 0) {
                    done(sum);
                }
            }
            for (var i = 0; i < n; i++) {
                start(i, finished);
            }
        };
    }

    function increment(x) {
        return x + 1;
    }

    return {
        'doxbee': { n: 1000, run: concurrently(function (i, done) {
            upload('a/b', false, done);
        }) },
        'doxbee-errors': { n: 1000, run: concurrently(function (i, done) {
            upload('a/b', true, done);
        }) },
        'doxbee-async': { n: 1000, run: concurrently(function (i, done) {
            uploadAsync('a/b', done);
        }) },
        'parallel': { n: 400, run: concurrently(function (i, done) {
            parallel(done);
        }) },
        'parallel-async': { n: 400, run: concurrently(function (i, done) {
            parallelAsync(done);
        }) },

        // `new P(executor)`, settled at once, never observed but the last.
        'construct': { n: 20000, run: function (n, done) {
            var last;
            function executor(resolve) {
                resolve(1);
            }
            for (var i = 0; i < n; i++) {
                last = new P(executor);
            }
            last.then(done);
        } },
        // `P.resolve(x).then(f)`: a settled promise and one reaction.
        'resolve-then': { n: 20000, run: concurrently(function (i, done) {
            P.resolve(1).then(done);
        }) },
        // One long chain built on a pending promise.
        'chain': { n: 20000, run: function (n, done) {
            var start, p = new P(function (resolve) {
                start = resolve;
            });
            for (var i = 0; i < n; i++) {
                p = p.then(increment);
            }
            p.then(done);
            start(0);
        } },
        // Many reactions on one pending promise.
        'fan-out': { n: 20000, run: function (n, done) {
            var start, left = n, sum = 0, p = new P(function (resolve) {
                start = resolve;
            });
            function reaction(x) {
                sum += x;
                if (--left === 0) {
                    done(sum);
                }
            }
            for (var i = 0; i < n; i++) {
                p.then(reaction);
            }
            start(1);
        } },
        // Each handler returns a promise its promise then follows.
        'adopt': { n: 10000, run: function (n, done) {
            var p = P.resolve(0);
            function next(x) {
                return P.resolve(x + 1);
            }
            for (var i = 0; i < n; i++) {
                p = p.then(next);
            }
            p.then(done);
        } },
        // A rejection that passes five promises on its way to a handler.
        'reject-catch': { n: 4000, run: concurrently(function (i, done) {
            P.reject(1).then(increment).then(increment).then(increment)
                .then(increment).then(increment).catch(done);
        }) },
        'all': { n: 20000, run: function (n, done) {
            var ps = [];
            for (var i = 0; i < n; i++) {
                ps.push(P.resolve(i));
            }
            P.all(ps).then(function (values) {
                done(values.length + values[n - 1]);
            });
        } },
        'race': { n: 20000, run: function (n, done) {
            var ps = [];
            for (var i = 0; i < n; i++) {
                ps.push(P.resolve(i));
            }
            P.race(ps).then(done);
        } },
        // A loop that awaits a settled promise at every step.
        'await-loop': { n: 20000, run: function (n, done) {
            kit.awaitLoop(env)(n).then(done);
        } }
    };
}

// What the two implementations differ in: bluebird's `promisify` and
// `coroutine`, against a hand-written lift and async functions, as in
// bluebird's suite.

function nativeKit(defer) {
    'use strict';
    return {
        defer: defer,
        lift: function (f) {
            return function () {
                var self = this, l = arguments.length, args = new Array(l + 1);
                for (var i = 0; i < l; ++i) {
                    args[i] = arguments[i];
                }
                return new Promise(function (resolve, reject) {
                    args[l] = function (err, value) {
                        if (err) {
                            reject(err);
                        } else {
                            resolve(value);
                        }
                    };
                    f.apply(self, args);
                });
            };
        },
        uploadAsync: function (env) {
            return async function (path, done) {
                try {
                    var blobId = env.one('stream');
                    var file = env.queryish().get();
                    blobId = await blobId;
                    file = await file;
                    await env.queryish().execWithin(env.tx);
                    var q = await env.createQuery(path, { id: 7 });
                    await q.execWithin(env.tx);
                    await env.queryish().execWithin(env.tx);
                    await env.queryish().execWithin(env.tx);
                    env.tx.commit();
                    done(7);
                } catch (e) {
                    env.tx.rollback();
                    done(-1);
                }
            };
        },
        parallelAsync: function (env) {
            return async function (done) {
                var queries = new Array(25);
                for (var i = 0; i < queries.length; ++i) {
                    queries[i] = env.queryish().execWithin(env.tx);
                }
                try {
                    var all = await env.P.all(queries);
                    env.tx.commit();
                    done(all.length);
                } catch (e) {
                    env.tx.rollback();
                    done(-1);
                }
            };
        },
        awaitLoop: function (env) {
            return async function (n) {
                var sum = 0;
                for (var i = 0; i < n; i++) {
                    sum += await env.P.resolve(1);
                }
                return sum;
            };
        }
    };
}

function bluebirdKit(defer, Bluebird) {
    'use strict';
    return {
        defer: defer,
        lift: function (f) {
            return Bluebird.promisify(f);
        },
        uploadAsync: function (env) {
            return Bluebird.coroutine(function* (path, done) {
                try {
                    var blobId = env.one('stream');
                    var file = env.queryish().get();
                    blobId = yield blobId;
                    file = yield file;
                    yield env.queryish().execWithin(env.tx);
                    var q = yield env.createQuery(path, { id: 7 });
                    yield q.execWithin(env.tx);
                    yield env.queryish().execWithin(env.tx);
                    yield env.queryish().execWithin(env.tx);
                    env.tx.commit();
                    done(7);
                } catch (e) {
                    env.tx.rollback();
                    done(-1);
                }
            });
        },
        parallelAsync: function (env) {
            return Bluebird.coroutine(function* (done) {
                var queries = new Array(25);
                for (var i = 0; i < queries.length; ++i) {
                    queries[i] = env.queryish().execWithin(env.tx);
                }
                try {
                    var all = yield env.P.all(queries);
                    env.tx.commit();
                    done(all.length);
                } catch (e) {
                    env.tx.rollback();
                    done(-1);
                }
            });
        },
        awaitLoop: function (env) {
            return Bluebird.coroutine(function* (n) {
                var sum = 0;
                for (var i = 0; i < n; i++) {
                    sum += yield env.P.resolve(1);
                }
                return sum;
            });
        }
    };
}
