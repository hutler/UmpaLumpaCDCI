// Standalone provider. Only the requested ref is exposed by the trusted host.
const extension = {
  resolve({ ref }, { refs }, progress) {
    progress(20, 'reading')
    if (!Object.hasOwn(refs, ref)) throw Error('missing ref')
    const { revision, tree_sha256 } = refs[ref]
    if (!/^[0-9a-f]{64}$/.test(revision)) throw Error('invalid index')
    return { revision, tree_sha256 }
  },
  sync(input, snapshot, progress) {
    progress(50, 'checking')
    if (input.revision !== snapshot.revision || input.tree_sha256 !== snapshot.tree_sha256)
      throw Error('unexpected revision')
    return snapshot
  }
}
