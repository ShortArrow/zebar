import { toaster } from '@glzr/components';

/** Returns a report that shows a failure of the app under `title`. */
export function showFailure(title: string) {
  return (err: unknown) => {
    toaster.show({
      title,
      description: String(err),
      variant: 'destructive',
    });
  };
}
