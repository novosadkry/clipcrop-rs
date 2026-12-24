/**
 * Calls back after so many seconds in which the page could work, unless the function that it
 * returns is called before. Phones stop a hidden page. One long timer would be over as soon
 * as the page goes on, before what it waits for had a chance to answer.
 */
export function patience(seconds: number, isOver: () => void): () => void {
  let left = seconds;
  const timer = setInterval(() => {
    left -= 1;
    if (left > 0) return;
    clearInterval(timer);
    isOver();
  }, 1000);
  return () => clearInterval(timer);
}
