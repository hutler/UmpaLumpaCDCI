const extension = {
  preview() { return { acceptable: true } },
  prepare() { return { prepared: true } },
  publish(input) {
    return { remote_id: input.operation, sha256: input.artifact.sha256 }
  },
  verify(input, receipt) {
    return { remote_id: input.remote_id, sha256: input.artifact.sha256,
      verified: receipt.remote_id === input.remote_id && receipt.sha256 === input.artifact.sha256 }
  },
  reconcile(input, receipt) {
    if (!receipt.remote_id) return { state: 'absent' }
    return { state: 'accepted', remote_id: receipt.remote_id, sha256: receipt.sha256 }
  }
}
