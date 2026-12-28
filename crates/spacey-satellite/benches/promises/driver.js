// Runs every workload of workloads.js against one promise implementation and
// prints one line each: name, checksum, and the best and the median time in
// nanoseconds per operation, tab separated. scripts/bench-promises.sh puts
// this after workloads.js, `var benchConfig = { ... }` and, for bluebird,
// bluebird itself (as `benchConfig.bluebird`), and runs it with an engine.
//
// It uses no timers, which the engine alone does not have: rounds and the
// fakes' callbacks run from a queue pumped by native promise jobs, the same
// way for every implementation and engine. Bluebird needs a `setTimeout` for
// its check for unhandled rejections, so an engine without one gets one that
// queues its callback likewise.

(function (config, globalThisObject) {
    'use strict';
    var NativePromise = Promise;
    var queue = [], pumping = false;

    function pump() {
        var batch = queue;
        queue = [];
        for (var i = 0; i < batch.length; i++) {
            batch[i]();
        }
        if (queue.length > 0) {
            NativePromise.resolve().then(pump);
        } else {
            pumping = false;
        }
    }
    function defer(callback) {
        queue.push(callback);
        if (!pumping) {
            pumping = true;
            NativePromise.resolve().then(pump);
        }
    }

    if (typeof setTimeout === 'undefined') {
        globalThisObject.setTimeout = defer;
    }

    var P = config.bluebird || Promise;
    var kit = config.bluebird ? bluebirdKit(defer, P) : nativeKit(defer);
    var workloads = makeWorkloads(P, kit);
    var names = Object.keys(workloads).filter(function (name) {
        return !config.filter || name.indexOf(config.filter) >= 0;
    });

    function measure(k) {
        if (k === names.length) {
            return;
        }
        var name = names[k], w = workloads[name];
        var times = [], began = Date.now(), warm = false, reps = 1, checksum;

        // One sample is `reps` runs, enough of them for Date.now's
        // milliseconds to be precise.
        function sample() {
            var left = reps, start = Date.now();
            function finished(sum) {
                checksum = sum;
                if (--left > 0) {
                    defer(once);
                    return;
                }
                var now = Date.now(), elapsed = now - start;
                if (!warm) {
                    if (elapsed < config.sampleMs) {
                        reps *= 2;
                    }
                    warm = elapsed >= config.sampleMs && now - began >= config.warmMs;
                } else {
                    times.push(elapsed * 1e6 / (reps * w.n));
                }
                if (times.length < config.samples) {
                    defer(sample);
                    return;
                }
                times.sort(function (a, b) {
                    return a - b;
                });
                console.log([name, checksum, times[0].toFixed(1),
                    times[times.length >> 1].toFixed(1)].join('\t'));
                defer(function () {
                    measure(k + 1);
                });
            }
            function once() {
                w.run(w.n, finished);
            }
            once();
        }
        defer(sample);
    }
    measure(0);
})(benchConfig, this);
