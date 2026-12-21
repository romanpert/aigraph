import { Component, memo } from "react";

export interface Props extends Base, Extra<string> {
  id: string;
}

export type Status = "ok" | "error";

enum Level {
  Low,
  High,
}

/**
 * A card for one piece.
 * @param id the piece
 */
export function PieceCard({ id }: Props) {
  return <div>{id}</div>;
}

export const Toolbar = ({ onSave }: { onSave: () => void }) => <button onClick={onSave}>ok</button>;

const Row = memo(function Row({ id }: Props) {
  return <PieceCard id={id} />;
});

export class Board extends Component<Props> implements Disposable {
  private cache = new Map();
  handleClick = () => {
    this.setState({ open: true });
  };
  render() {
    return <Row id="1" />;
  }
}

export function useLevel() {
  const inner = () => Level.Low;
  return inner();
}

export const LIMIT = 10;

export default function Page() {
  return <Toolbar onSave={save} />;
}
