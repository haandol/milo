/** A task the console repeats while it is in view. */
export interface PollTask {
  run: () => void
  everyMs: number
}

/**
 * Repeats each task every `everyMs` while the document is visible and stops while it is hidden, so a console in
 * a background tab sends no requests; once it is visible again every task runs at once and repeats from then.
 * Tasks guard their own overlap. Answers the function that stops polling.
 */
export function pollWhileVisible(tasks: PollTask[], view: Document = document): () => void {
  let timers: ReturnType<typeof setInterval>[] = []
  const pause = () => {
    timers.forEach(clearInterval)
    timers = []
  }
  const resume = () => {
    pause()
    timers = tasks.map((task) => setInterval(task.run, task.everyMs))
  }
  const changed = () => {
    if (view.visibilityState === 'hidden') {
      pause()
      return
    }
    tasks.forEach((task) => task.run())
    resume()
  }
  view.addEventListener('visibilitychange', changed)
  if (view.visibilityState !== 'hidden') resume()
  return () => {
    view.removeEventListener('visibilitychange', changed)
    pause()
  }
}
