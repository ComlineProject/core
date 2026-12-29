# Comline IDL Grammar Reference

## Introduction

The Comline IDL (Interface Definition Language) uses a modern rust-sitter parser to define data structures, enums, and protocols for cross-language communication.

## Supported Declarations

### 1. Use

Bring in names from another schema or package:

```idl
use std::validators::StringBounds       // one name
use package::types                      // a schema, used as `types::User`
use package::types::User as Account     // under another name
use package::types::{User, Session}     // several names
use package::types::*                   // every name
```

### 2. Constants

Define compile-time constants with specific types:

```idl
const MAX_USERS: u32 = 1000
const API_VERSION: string = "v1.0"
const ENABLED: bool = true
const MIN_VALUE: s8 = -128
```

**Supported Types:**
- Unsigned integers: `u8`, `u16`, `u32`, `u64`
- Signed integers: `s8`, `s16`, `s32`, `s64`
- Booleans: `bool`
- Strings: `string`

The value can be a literal, another constant by its [name](#names) (`LIMIT`,
`limits::LIMIT`), or an integer type's bound (`u32::MIN`). A constant or a bound
has to be the type's kind of value, and fit it. The same value forms work as
struct-field and validator-property defaults, and as a validator's arguments.

An f-string (`f"page {N} of {total}"` - `{path}` placeholders, `{{`/`}}`
escapes) parses in the same places but isn't resolved to a value yet: a
constant's is refused, and a default's is left out.

### 3. Structs

Define data structures with typed fields:

```idl
struct User {
    id: u64
    name: string
    email: string
    active: bool
}
```

**With Arrays:**
```idl
struct Container {
    items: string[]           // Dynamic array
    buffer: u8[256]        // Fixed-size array
    data: CustomType[]     // Custom type arrays
}
```

**With Default Values:**
```idl
struct Config {
    retries: u32 = 3
    label: string = "default"
    optional timeout: s64 = -1
}
```
A default composes with `optional` and uses the same value grammar as
`const`. Where the field's type is an enum, a name is one of its variants (not
checked yet); anywhere else it is a constant.

### 4. Enums

Define enumeration types with named variants:

```idl
enum Status {
    Active
    Inactive
    Pending
}

enum Color {
    Red
    Green
    Blue
}
```

### 5. Protocols

Define RPC-style service interfaces with functions:

```idl
protocol UserService {
    function getUser(u64) returns User
    function createUser(string, string) returns u64
    function listUsers() returns User[]
    function deleteUser(u64) returns bool
}
```

**Function Syntax:**
- `function NAME(ARG_TYPES...) returns RETURN_TYPE`
- No arguments: `function reset() returns bool`
- No return: `function notify(string)`  
- Multiple args: `function process(string, u32, bool) returns s64`
- Named args (optional): `function process(name: string, age: u32) returns bool`
  - a bare type and a `name: Type` pair can be mixed freely in the same
    argument list; the name (when given) is carried through to generated
    code instead of a synthesized `arg0`/`arg1`

### 6. Annotations

Attach `@key=value` metadata above a struct, a field, a protocol, or a
function - one annotation per line, stacked if there's more than one:

```idl
@deprecated="use Item"
struct Product {
    @deprecated=true
    legacy_sku: string

    id: u64
}
```

The value can be a scalar - a number, a string, or a bare identifier - or a
list of named calls with keyword arguments:

```idl
struct Message {
    @validators=[StringBounds(min_chars=3, max_chars=12)]
    recipient: string
}
```

A validator is called by its [name](#names), which can be a path:
`[common::Short(most=limits::LIMIT)]`.

A dictionary value can also be written as a call, `@key(name = value, ...)`,
which is the same as `@key = { name = value, ... }` (writing both on one
annotation is an error). An argument takes annotations like a field does,
before its name:

```idl
protocol Billing {
    function upload(@unverified(bounded_size = "legacy blob") data: u8[]);
}
```

Any name parses, but a build only takes the annotations core knows
(`KNOWN_ANNOTATIONS` in `schema/idl/annotations.rs`), each where it goes:

- **A name core doesn't know** is an error, `annotations::unknown`, with the
  name it was likely meant to be.
- **A known one in the wrong place,** such as `@timeout_ms` on a struct, is an
  error, `annotations::misplaced`, saying where it goes.

Annotations are captured into the IR (as `FrozenUnit::Property` on the
declaration). `@validators` is recorded, not enforced (see the validators
design note), but the validators it names, and their arguments, are checked.

### 7. Docstrings

Attach documentation with `///` line comments (note: three slashes, not
two) directly above a `const`, `struct`, a field, `enum`, `protocol`, or
`function`. A docstring can be one line or several consecutive `///`
lines; each line is either a plain description or an `@name: description`
line documenting one field/argument:

```idl
/// Checks if a string length is within bounds.
/// @min_chars: Minimum length of the string.
struct StringBounds {
    min_chars: u32
}
```

A docstring composes with `optional`/a default value/annotations on a
field - when combined, it goes first:

```idl
struct Product {
    /// The item's stock keeping unit, retired in v2.
    @deprecated=true
    optional legacy_sku: string
}
```

Consecutive `///` lines are joined with newlines into one string and
stored as-is (the `@name:` form isn't parsed into separate per-parameter
data - it's just text). **A `///` line only parses immediately before
something that can carry a docstring** - unlike a plain `//` comment,
which can go anywhere and is silently discarded, a misplaced `///` (at
the end of a file, or before a declaration kind with no docstring slot,
like `use`) is a parse error. As with annotations, nothing in the
compiler reads a populated docstring yet - it's captured in the compiled
schema, but doesn't currently affect generated code.

### 8. Error Types

Declare a named error with `error NAME { message = "..." <fields> }`.
`message` is required - every error has one - and can be followed by zero
or more ordinary fields (annotations/`optional`/defaults all work on them,
same as struct fields):

```idl
error NotFoundError {
    message = "{self.id} was not found"
    id: u64
}
```

**Message interpolation:** a single brace substitutes a dotted-path value
- `{self.id}` above becomes whatever `id` is at the point the error is
raised. A **doubled** brace (`{{` / `}}`) is an escaped literal `{`/`}`
character instead - since a single brace always attempts interpolation,
write `{{404}}` for the literal text `{404}`, not `{404}` (which is a
parse error, since `404` isn't a valid path). The same interpolation is
available in an [f-string](#2-constants) value (`f"..."`); a plain `"..."`
string anywhere - `const`, annotation, field default - stays literal.

**Declaring that a function can throw one:** append `! ErrorName` after
the return type:

```idl
protocol UserService {
    function get(u64) -> User ! NotFoundError;
}
```

A function that can fail in more than one way lists them, comma-separated:

```idl
protocol UserService {
    function get(u64) -> User ! NotFoundError, DeniedError;
}
```

`! ErrorName` is only a reference - the thrown error's fields aren't bound
to any of the function's arguments (no `! NotFoundError(some.expr)` form
yet).

The [name](#names) is an `error`'s, declared here or in another schema, and can
be a path: `! common::NotFoundError`. Rejected at build:

- a name that isn't in scope (`reference::not-in-scope`), which suggests the
  `use` or the path to write, or the closest error when it looks like a typo
- a name that resolves to something other than an `error` - a `struct`, an
  `enum` (`validation::throw-not-an-error`). Only an `error` has a slot in
  the schema's error space, so only an `error` has an ordinal to travel as,
  and only an `error` carries the required `message`
- the same error listed twice, by one name or two
  (`validation::duplicate-throw`)
- two different errors declared with the same name, anywhere in the schema
  (`reference::defined-twice`). A path or an alias doesn't help: a schema has
  each error it throws under the name it was declared with

A bare `!` with no name after it, and a trailing comma, are both parse
errors.

## Type System

### Primitive Types

| Type | Description | Example |
|------|-------------|---------|
| `u8` - `u64` | Unsigned integers | `count: u32` |
| `s8` - `s64` | Signed integers | `offset: s32` |
| `f32`, `f64` | Floating point (partial support) | `ratio: f32` |
| `bool` | Boolean | `enabled: bool` |
| `string` | String | `name: string` |

**Naming convention:** the leading letter is the sign, the number is the
bit width - `u` = unsigned (`u8`...`u64`), `s` = signed (`s8`...`s64`),
`f` = floating point (`f32`, `f64`). Many languages (C, Rust, Zig, ...)
spell signed integers with an `i` prefix instead - Comline uses `s`
deliberately: paired against `u`, `s`/`u` reads unambiguously as
signed/unsigned at a glance, whereas `i` more easily reads as just
"integer" and leaves the sign implicit. This is the only spelling the
grammar recognizes as a primitive keyword; code generators are
responsible for translating `s8`...`s64` to whatever their target
language natively calls a signed integer (e.g. the Rust generator emits
`i8`...`i64`, since that's Rust's own spelling, not Comline's).

### Custom Types

Reference user-defined types by name:

```idl
struct Message {
    sender: User        // Custom type
    status: Status      // Enum type
}
```

### Array Types

**Dynamic Arrays:**
```idl
items: string[]
users: User[]
```

**Fixed-Size Arrays:**
```idl
buffer: u8[256]
ids: u64[10]
```

**Nested Arrays (supported):**
```idl
matrix: u32[][]
```

## Syntax Rules

### Whitespace

Whitespace (spaces, tabs, newlines) is flexible:

```idl
// All valid:
struct User { name: string }
struct   User   {   name  :  string   }
struct User {
    name: string
}
```

### Comments

Single-line comments with `//`:

```idl
// This is a comment
use std // Inline comment

struct User { // Comment here
    name: string // And here
}
```

### Identifiers

- Start with letter or underscore
- Can contain letters, numbers, underscores
- Case-sensitive

```idl
struct MyType_123 { ... }  // ✅ Valid
struct _Private { ... }     // ✅ Valid
struct 123Invalid { ... }   // ❌ Invalid
```

### Names

A type, a constant, an error after `!` and a validator are named the same way,
as in Rust:

- **by its name**, where the schema declares it, or a `use` brings that name in:
  `use package::limits::LIMIT`, `use package::limits::{LIMIT, WORD}`,
  `use package::limits::*`. `use package::limits::LIMIT as MOST` brings in `MOST`
  instead
- **by a path from a namespace** a `use` brings in: `limits::LIMIT` after
  `use package::limits`
- **by a path from a root**, with no `use`: `package::limits::LIMIT`,
  `parent::limits::LIMIT`, `self::nested::LIMIT`,
  `std::validators::StringBounds`, or a dependency's name

`use package::limits` brings in the name `limits`, and nothing in it: after it,
a `LIMIT` on its own is not in scope.

One name can't be two things in a schema, whether it declares them or a `use`
brings them in (`reference::defined-twice`): `as` renames one of them. Only what
a `*` brings in gives way to the rest.

## Complete Example

```idl
// User management system
use std

const MAX_USERS: u32 = 1000
const DEFAULT_ROLE: string = "user"

enum UserRole {
    Admin
    User
    Guest
}

enum Status {
    Active
    Inactive
    Suspended
}

struct User {
    id: u64
    username: string
    email: string
    role: UserRole
    status: Status
    tags: string[]
}

struct UserList {
    users: User[]
    total: u32
    page: u32
}

protocol UserService {
    function getUser(u64) returns User
    function createUser(string, string, UserRole) returns u64
    function listUsers(u32, u32) returns UserList
    function updateUser(u64, string) returns bool
    function deleteUser(u64) returns bool
    function searchUsers(string) returns User[]
}

protocol AuthService {
    function login(string, string) returns string
    function logout(string) returns bool
    function validateToken(string) returns bool
}
```

## Best Practices

1. **Use clear names**: Prefer `user_id` over `uid`
2. **Group related types**: Keep related structs/enums together
3. **Document complex types**: Use comments for non-obvious designs
4. **Consistent naming**: Choose a naming convention and stick to it
5. **Logical ordering**: Use → Constants → Types → Protocols

## Grammar Limitations

**Not Yet Supported:**
- Postfix optional type syntax (`Type?`) - the `optional` prefix keyword
  (`optional name: Type`) is supported (see Structs above)
- Argument-binding on a `throws` clause (`! ErrorName(some.expr)`) - names
  (`! ErrorName`, `! common::ErrorName`, `! A, B`) are supported (see Error
  Types above)

**Coming Soon:**
These features are planned for future releases.
