interface Point { x: number; y: number }
type Pair<T> = [T, T];
function dist(p: Point, q: Point): number { return Math.sqrt((p.x - q.x) ** 2 + (p.y - q.y) ** 2); }
const pair: Pair<Point> = [{ x: 0, y: 0 }, { x: 3, y: 4 }];
dist(pair[0], pair[1]) as number;
