# Recipe tables

Recipe tables store structured recipe data in normal Markdown text. The browser
preview asks the authenticated `xo-syncd` instance to validate the block and
render a merge-table SVG. The source stays in the note, is synchronized as
ordinary Markdown, and remains readable to clients that do not render this
format.

## YAML format

Use the `recipe-grid` fence. YAML is recommended:

````markdown
```recipe-grid
title: Lemon dressing
yield: 2 servings
prep:
  - Set out a small bowl.
nodes:
  - id: oil
    qty: 2
    unit: tbsp
    name: Olive oil
  - id: lemon
    qty: 1
    unit: tbsp
    name: Lemon juice
  - id: whisk
    op: Whisk together
    inputs: [oil, lemon]
  - id: finish
    op: Taste and serve
    inputs: [whisk]
```
````

The recipe object has:

- `title` and `yield`: required nonempty strings. `yield` is descriptive text.
- `prep`: optional list of strings for non-consuming work such as preheating an
  oven or greasing pans.
- `nodes`: required nonempty list. Every node has a unique `id` and is exactly
  one of:
  - Ingredient: required nonempty `name`; optional nonnegative numeric `qty`
    and string `unit`. Missing quantity means unspecified, not zero.
  - Operation: required nonempty `op` and nonempty ordered `inputs` list of node
    IDs. Operation nodes cannot have ingredient fields.

Unknown keys, malformed types, duplicate IDs, self/missing inputs, cycles,
disconnected nodes, and invalid graphs are rejected. Forward references are
allowed. Input order is significant: it determines the order of ingredient
rows.

## Graph and reuse rules

The supported graph is a single connected merge tree ending in exactly one
operation. Each node other than the final output has one consumer. Merge inputs
must form a contiguous set of ingredient rows. A unary operation can follow
another operation and keep the same vertical span; ordinary sequential steps
are valid.

Do not refer to an ingredient or intermediate output from multiple operations.
The schema does not describe what portion is used by each consumer. Split
reused quantities into distinct ingredient nodes instead:

```yaml
- id: salt_brine
  qty: 20
  unit: g
  name: Salt for brine
- id: salt_finish
  qty: 2
  unit: g
  name: Salt to finish
```

Keep prep actions that do not consume ingredients in `prep`, above the grid,
not as operation nodes.

## JSON alternative

JSON has the same schema and uses the same parser. No `format` field is needed.
Use JSON inside the same `recipe-grid` fence:

````markdown
```recipe-grid
{"title":"Lemon dressing","yield":"2 servings","prep":[],"nodes":[{"id":"oil","qty":2,"unit":"tbsp","name":"Olive oil"},{"id":"lemon","qty":1,"unit":"tbsp","name":"Lemon juice"},{"id":"whisk","op":"Whisk together","inputs":["oil","lemon"]}]}
```
````

## Scaling and rendering

Ingredient quantities can be scaled with the Rust builder/API without modifying
the original document. Scaling multiplies numeric ingredient quantities only;
it does not rewrite operation text, prep notes, temperatures, times, or the
free-text yield.

The PWA requests SVG rendering from the configured server using the current
recipe block. Rendering is authenticated and uses a bounded on-disk cache under
the server state directory. Cached SVGs are disposable server-derived data,
contain recipe text, and are not synchronized as note attachments. Restrict and
back up the server state directory accordingly. Do not send raw HTML, SVG,
scripts, or image markup in labels; labels are rendered as text.

When disconnected, the note remains available but the server-rendered table
cannot be regenerated. The browser shows the original fenced source until the
server can render it. A malformed block similarly falls back to readable source
with an error message. The native TUI and external Markdown readers always see
the plain-text fence.

Initial bounds are 64 KiB per block, 256 nodes, 32 prep items, graph depth 64,
and 1,024 characters per label. These limits protect parsing, layout, and SVG
generation.
