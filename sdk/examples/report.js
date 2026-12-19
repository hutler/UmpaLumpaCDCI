const extension = {
  parse(input, resources) {
    const { passed, failed, skipped } = JSON.parse(resources.text)
    return { passed, failed, skipped, evidence: [input.report] }
  }
}
