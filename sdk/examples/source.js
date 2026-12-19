const extension = {
  resolve(input, snapshot) {
    return { revision: snapshot.revision, tree_sha256: snapshot.tree_sha256 }
  },
  sync(input, snapshot) {
    if (input.revision !== snapshot.revision || input.tree_sha256 !== snapshot.tree_sha256)
      throw Error('snapshot changed')
    return { revision: input.revision, tree_sha256: input.tree_sha256 }
  }
}
