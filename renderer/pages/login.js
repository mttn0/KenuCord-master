import { useEffect } from 'react';
import { useRouter } from 'next/router';
import LoginForm from '../components/LoginForm';
import { useChatContext } from '../context/ChatContext';

// Çıkış sonrası varılan giriş sayfası. Bağlıyken burada durmak anlamsız:
// ana sayfaya dönülür. Giriş formunun kendisi LoginForm'dur.
export default function LoginPage() {
  const { isConnected } = useChatContext();
  const router = useRouter();

  useEffect(() => {
    if (isConnected) {
      router.replace('/');
    }
  }, [isConnected, router]);

  return <LoginForm />;
}
