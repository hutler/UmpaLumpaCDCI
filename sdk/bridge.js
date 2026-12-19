// Synchronous wire-v1 bridge. No module loader, system bindings or ambient resources.
function connect(manifest, hello) {
  const { identity, actions, wire } = manifest
  const { request } = hello
  if (hello.type !== 'hello' || !wire.includes(1) || !hello.wire.includes(1) ||
      !hello.required.every(a => actions.includes(a)) ||
      !actions.every(a => Object.hasOwn(extension, a) && typeof extension[a] === 'function'))
    throw Error('incompatible')
  const progress = []
  function emit(percent, stage) {
    if (progress.length >= 1024) throw Error('progress limit')
    progress.push({ type: 'progress', request, percent, stage })
  }
  return {
    progress,
    ready: { type: 'ready', request, wire: 1, identity, supports: actions },
    receive(frame, resources) {
      if (frame.request !== request) throw Error('wrong session')
      if (frame.type === 'cancel') return { type: 'error', request, code: 'cancelled' }
      const { action, input } = frame
      if (frame.type !== 'execute' || !hello.required.includes(action)) throw Error('unexpected action')
      const output = extension[action](input, resources, emit)
      return { type: 'result', request, action, output }
    },
  }
}
