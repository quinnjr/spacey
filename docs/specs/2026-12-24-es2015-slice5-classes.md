# ES2015 slice 5: classes

Part of [the ES2015 design](2026-12-12-es2015-design.md), after
[slice 4, generators](2026-12-24-es2015-slice4-generators.md).

## Goal

Classes (ES2015 14.5) and `super` (12.3.5):

- class declarations and expressions, with `extends`;
- constructors, methods, static methods, getters, setters and generator
  methods, with computed keys;
- `super(...)` in derived constructors;
- `super.x` and `super[x]` in methods (of classes and object literals),
  in constructors, and in the arrow functions and direct eval code inside
  them;
- the `this` of derived constructors, uninitialized until `super()`;
- built-ins that can be subclassed: native constructors honour
  `new.target`;
- `Symbol.species` on `Array` and `RegExp`, and ArraySpeciesCreate in the
  `Array.prototype` methods that create arrays.

Class fields, private names and static blocks are ES2022 and stay out.

## Syntax

The AST gains:

```rust
pub struct Class {
    pub id: Option<Identifier>,
    pub super_class: Option<Box<Expression>>,
    pub constructor: Option<FunctionExpression>,
    pub members: Vec<ClassMember>,
    pub span: Span,                     // the whole class, for toString
}

pub struct ClassMember {
    pub key: PropertyKey,
    pub value: FunctionExpression,      // is_generator for `*m() {}`
    pub kind: PropertyKind,             // Init, Get or Set
    pub is_static: bool,
}

Expression::Class(Box<Class>)
Expression::Super                        // only as a member's object
Expression::SuperCall(Vec<Expression>)   // `super(args)`, spread allowed
```

A class declaration `class C { ... }` is parsed as
`let C = class C { ... };`, which binds the same way (14.5.15: the outer
binding is a mutable lexical binding, in its TDZ until the class is
defined). So the scope code of slice 1 covers it unchanged: hoisting, TDZ,
redeclaration, global lexical bindings, eval code, and the rule against
declarations in single-statement positions.

`super.x` and `super[x]` are member expressions whose object is
`Expression::Super`. That way calls, assignments, compound assignments,
updates, `delete` and destructuring targets (including `for`-`in` and
`for`-`of` heads) reach them through the paths members already take. Each
path checks for a `super` object first and emits the super opcodes.

Rules (early errors, 14.5.1 and 12.3.5.1):

- All of a class, its heritage included, is strict code.
- Members are separated by optional `;`. A member named `constructor`
  that is not static must be a plain method: not a getter, setter or
  generator. There can be only one. A static member may not be named
  `prototype`. These checks use the key's string value, so `'constructor'`
  counts, but a computed key never does.
- `super.x` and `super[x]` are allowed in methods, getters, setters and
  constructors of classes and object literals, and in arrow functions
  inside them. `super(...)` is allowed only in the constructor of a class
  with `extends` and in arrow functions inside it. Anywhere else, plain
  functions included, `super` is a SyntaxError. So is `super` alone, and
  `new super()`. `new super.x()` is allowed.
- A class declaration needs a name, except in `export default` (slice 10).
  It is a lexical declaration, so it is not allowed where a single
  statement is expected.
- The class's name cannot be `yield` (strict) or `let`, and must not
  repeat another lexical name in its scope.

The parser reads `super(`, `super.` and `super[` anywhere, and rejects any
other `super` and `new super()`. The compiler decides where `super` is
allowed, as it does for `new.target`. It walks out of arrow functions to
the nearest function's state (`super_property` for methods, accessors and
constructors; `super_call` for derived constructors), and in eval code it
reads the flags of the call site's `EvalScope`.

### TypeScript

In TypeScript mode a class is read as `tsc` emits it for an ES2015
target:

- The heritage's type arguments (`extends B<T>`) and `implements` are
  skipped.
- These are erased: member modifiers (`public`, `private`, `protected`,
  `readonly`, `abstract`, `declare`, `override`), index signatures,
  overload, abstract and `declare` method signatures without a body,
  `?` and `!` marks, and field declarations without an initializer.
- Parameter properties and initialized instance fields become
  `this.name = value` statements in the constructor: after the parameter
  initialization in a base class, and after the `super(...)` statement in a
  derived one. That statement must be a statement of the body. A class
  without a constructor gets one, `constructor() { super(...arguments); }`
  when derived.
- An initialized static field is assigned to the class after its members,
  with its value evaluated in a static method of its own. `this` is the
  class and `super` works there.
- A computed field name is a SyntaxError.

## Scope

The class body gets a scope of its own, holding an immutable binding of
the class name (when it has one). That binding is in its TDZ while the
heritage expression is evaluated, which makes `class C extends C {}` a
ReferenceError. It is initialized once the constructor and its members
exist. Assigning to it is a TypeError, since class code is strict.

## Evaluation

`ClassDefinitionEvaluation` (14.5.14) compiles to:

```
ResetLexical(name)               ; the inner binding, in its TDZ
[heritage]                       ; only with `extends`
Closure(constructor)
CreateClass / CreateDerivedClass ; [heritage?, F] -> [F, proto]
for each member:
    Dup (proto) or Pick(1) (F)   ; the home object
    [key; ToPropertyKey]         ; computed keys (else a constant operand)
    Closure(member)
    [SetHomeObject(depth)]       ; only if it may use `super`
    [SetFunctionName]            ; computed keys
    DefineMethod / DefineMethodGetter / DefineMethodSetter
Pop                              ; [F]
Dup; store the inner binding
```

`CreateDerivedClass` does (step 6):

- `null` gives `protoParent = null` and `constructorParent =
  %FunctionPrototype%`;
- a value that is not a constructor is a TypeError;
- otherwise `protoParent` is `heritage.prototype`, which must be an object
  or `null` (TypeError otherwise), and `constructorParent` is the
  heritage.

Without `extends`, the parents are %ObjectPrototype% and
%FunctionPrototype%. It then:

- creates `proto`;
- gives the constructor `F` (which `Closure` made without a `prototype`)
  `[[Prototype]] = constructorParent` and `[[HomeObject]] = proto`;
- defines `F.prototype = proto` (not writable, enumerable or
  configurable);
- defines `proto.constructor = F` (writable and configurable, not
  enumerable).

The `DefineMethod*` opcodes define non-enumerable properties: methods are
writable and configurable, accessors configurable. Object literals keep
`DefineField`, `DefineGetter` and `DefineSetter`, and also gain
`SetHomeObject` for their methods and accessors.

`SetHomeObject` is emitted only for functions that may use `super`: their
body, their arrow functions or their direct eval code mentions it. The
scan is the one that finds the arrow functions' use of `this`.

### Constructors

Templates gain two kinds: `TemplateKind::BaseConstructor` and
`TemplateKind::DerivedConstructor`. Both are constructors. Calling either
without `new` is a TypeError ("Class constructor C cannot be invoked
without 'new'").

- **Base**: `[[Construct]]` makes `this` from `new.target.prototype`, as it
  does for functions today.
- **Derived**: `this` starts uninitialized. The constructor keeps its
  `this` in the hidden lexical-`this` local. That local starts holding the
  uninitialized marker, and every read of `this` in the body (or in an
  arrow function inside it, through the capture) is followed by
  `CheckInit`. The ReferenceError says "Must call super constructor in
  derived class before accessing 'this'".

A class without a `constructor` gets a default one. In a base class it is
an empty body. In a derived class its prologue is `LoadCallee;
GetSuperConstructor; SuperCallForward`, which passes the constructor's
own arguments to the parent without iterating them (the ES2022 change
that Test262 follows), and binds `this` as `super(...)` does.

When a derived constructor returns (after its `finally` blocks, so in the
loop when its frame is popped), its result is:

- an object, returned as is;
- `undefined`, which gives the `this` local, or a ReferenceError if
  `super()` never ran;
- anything else, which is a TypeError.

The template records the slot of the `this` local for this. The error is
thrown in the caller's frame, as a throw from `[[Construct]]` is.

### `super(...)`

```
LoadCallee (or the #fn capture in an arrow or eval code)
GetSuperConstructor              ; [F] -> [F.[[GetPrototypeOf]]()]
args...
SuperCall(n) / SuperCallSpread   ; [parent, args] -> [this value]
<this binding, unchecked>
ThrowIfInitialized               ; [value, current] -> [value]
Dup; store the this binding
```

`SuperCall` checks that the parent is a constructor, after the arguments
(as 12.3.5.1 orders it), and constructs it with the frame's `new.target`
(which arrow functions take from their creator). A derived constructor
whose arrow functions or direct eval code call `super()` keeps its callee
in a hidden `#fn` local that they capture.

### `super.x`

```
this (checked in derived constructors)
key; ToPropertyKey               ; a constant for `super.x`
home object                      ; LoadHomeObject, or the #home capture
SuperBase                        ; [home] -> [home.[[GetPrototypeOf]]()]
SuperGet                         ; [this, key, base] -> [value]
SuperSet                         ; [this, key, base, value] -> [value]
```

- `this` is read before the key, as Test262 has it (ES2015 reads the key
  first).
- `SuperGet` and `SuperSet` throw a TypeError when the base is `null`,
  and use `this` as the receiver.
- `SuperSet` throws when `[[Set]]` fails in strict code.
- Calls compile to `this; <super.x as above>; args; CallMethod`.
- Compound assignment and update use a new `Dup3` where members use
  `Dup2`, and a postfix update a new `Rot5` where members use `Rot4`.
- `delete super.x` evaluates the reference, then `DeleteSuper` throws a
  ReferenceError (12.5.4.2).

`LoadHomeObject` reads the running function's `[[HomeObject]]`. A method
whose arrow functions or direct eval code use `super` keeps its home
object in a hidden `#home` local that they resolve like any other
captured name. Direct eval code knows whether `super` is allowed from
the `super_property` and `super_call` flags of the call site's
`EvalScope`.

## Built-ins

- Native constructors honour `new.target` without each being changed.
  `new` still makes a `this` for a native from `newTarget.prototype` (the
  embedding API promises native and host constructors that object). When
  `newTarget` is not the callee, as in a subclass's `super()`, and the
  native returns an object other than that `this` (every built-in
  constructor makes its own), the object takes the prototype the `this`
  was given. So `newTarget.prototype` is read once, before the arguments
  are converted, and when it is no object the built-in's own default
  stays (the callee's realm's, where the specification takes
  `newTarget`'s). `Object` returns the `this` when `newTarget` is a
  subclass (19.1.1.1 step 1). So `class A extends Array {}` makes array
  exotic objects whose prototype is `A.prototype`, and the same holds for
  `Function`, `GeneratorFunction`, `String`, `Boolean`, `Number`, `Date`,
  `RegExp`, `Error` and the native errors.
- `Symbol.species`, with `Array[@@species]` and `RegExp[@@species]`:
  getters that return `this`, named `get [Symbol.species]`.
- ArraySpeciesCreate (9.4.2.3) in `concat`, `filter`, `map`, `slice` and
  `splice`.
- `Function.prototype.toString` gives a class's source text, from the
  class's span.

## Out of scope

- Class fields, private names, static blocks and accessors' `auto`
  keyword: ES2022 and later.
- `export default class {}`: slice 10.
- `Symbol.species` of `Map`, `Set`, `Promise`, `ArrayBuffer` and typed
  arrays: slices 6, 7 and 9, with those built-ins.

## Testing

- Parser tests:
  - class syntax and the member rules;
  - where `super` and `super()` are allowed, including arrow functions,
    nested functions and object literals;
  - strictness;
  - the backtracking snapshot.
- Codegen tests: `CreateClass` and the member opcodes, `SetHomeObject`
  only where needed, the default derived constructor, the declaration
  rules.
- Interpreter tests, with operands, locals and frames left empty after
  each script:
  - the shape of class objects (attributes, prototypes, names);
  - calling a class constructor without `new`;
  - derived `this` before and after `super()`, a second `super()`,
    `super()` in an arrow function, derived results;
  - `super` property get, set, call, compound assignment and delete;
  - `super` in object literal methods and in direct eval;
  - subclassing `Array`, `Error`, `RegExp`, `Function`, `Boolean`,
    `Number`, `String` and `Date`;
  - `Symbol.species`;
  - classes surviving collection.
- A "Classes" section of `tests/es6_compliance.js`.
- Test262: `language/statements/class`, `language/expressions/class`,
  `language/expressions/super`, the subclassing directories of
  `built-ins`, `Symbol.species` and the class cases of other directories.
  Each passing test leaves the expected list, with no new failures in
  either subset.

## Done when

The tests above pass, the expected lists shrink with no new failures,
`TODO.md` ticks slice 5, and the parser and compiler frames are no larger
than slice 4's.
