const extension = {
  run(input, resources, progress) {
    progress(25, 'reading')
    if (input.recipe !== 'uppercase') throw Error('unknown recipe')
    return { exit_code: 0, files: { result: resources.text.toUpperCase() } }
  }
}
