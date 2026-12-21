import { api } from "@/lib/api";
import * as Icons from "./icons";

function onError(e: Error) {}

export function Panel({ rows, onPick }: PanelProps) {
  const [open, setOpen] = useState(false);
  const { data } = useQuery({ queryKey: ["x"], queryFn: fetchRows });
  const save = useMutation({ mutationFn: (x: Piece) => repo.save(x), onError });
  console.log(data);
  const when = new Date();
  const client = new ApiClient(config);
  return (
    <Card onClick={onPick} onHover={handleHover}>
      {rows.map((r) => <Icons.Row key={r.id} {...r} />)}
      <Suspense><Body /></Suspense>
    </Card>
  );
}
