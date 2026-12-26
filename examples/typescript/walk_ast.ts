import assert from 'node:assert/strict'
import { parse } from '../../crates/ferrosql-node/index.js'

// The tree is a flat list, the root first; each node names the index of its parent
const [tree] = parse('SELECT name FROM users WHERE id = 1')
assert.ok(tree)
assert.ok(tree[0]?.c?.endsWith('Select'))

const depth = (i: number): number => (i === 0 ? 0 : 1 + depth(tree[i]!.i!))
tree.forEach((node, i) => {
  console.log('  '.repeat(depth(i)) + (node.c?.split('.').at(-1) ?? JSON.stringify(node.v)))
})
